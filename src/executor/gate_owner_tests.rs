use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use crate::contracts::authority::{Budget, BudgetUnit, Grant, Scope, SecurityEpoch};
use crate::contracts::binding::{BindingError, BindingField};
use crate::contracts::command::{Command, CommandContent, CommandKind};
use crate::contracts::effect::{EffectIntent, EffectOutcome, ReconciliationStrategy};
use crate::contracts::ids::{CommandId, EffectId, OperationId, RunId, TenantId, WorkerId};
use crate::contracts::replay::{CapabilitySnapshot, PolicySnapshot, ValiditySnapshot};
use crate::runtime::error::RuntimeError;
use crate::runtime::owner::EffectOwner;
use crate::runtime::payload::WorkProposal;
use crate::runtime::projection::FoldProjection;
use crate::runtime::protocol::{ProtocolCapability, ProtocolOffer};
use crate::runtime::{Runtime, RuntimeSettings, TickItem};
use lgwks_runtime::kernel::cap::{Auth, Cap};
use lgwks_runtime::kernel::clock::Clock;
use lgwks_runtime::kernel::gate::GrantSet;

use super::super::{Report, receipt};
use super::ExecError;
use super::owner::{Finished, Step, TaskOwner};
use crate::admitted::admitted;
use crate::executor::sim_tree::ROOT;

/// Builds a leaseless proof that covers the first capability but not the
/// second one: no expiry to advance, so the verdict turns on coverage alone.
fn proof_and_required(seed: u8) -> Result<(Auth, [Cap; 2]), Box<dyn std::error::Error>> {
    let granted = Cap::new(format!("larry.granted.{seed}"));
    let missing = Cap::new(format!("larry.missing.{seed}"));
    let proof = GrantSet::empty()
        .grant(granted.clone())
        .issue(std::slice::from_ref(&granted))?;
    Ok((proof, [granted, missing]))
}

/// Builds one intent with a deterministic tenant and operation identity.
fn intent(seed: u8, tenant: TenantId) -> EffectIntent {
    EffectIntent::new(
        admitted(EffectId::from_bytes, [seed; 16]),
        admitted(OperationId::from_bytes, [seed; 16]),
        admitted(RunId::from_bytes, [seed; 16]),
        tenant,
        ReconciliationStrategy::Queryable,
        SecurityEpoch::INITIAL,
    )
}

/// The task body's outcome, shared with the gate through one slot.
type BodyOutcome = Result<super::Report, ExecError>;

/// The slot that stays empty unless the body runs.
type BodySlot = Finished<Report>;

/// An owner whose one step runs `work` for the operation `seed` names.
fn owner_of(
    tenant: TenantId,
    epoch: SecurityEpoch,
    seed: u8,
    work: impl FnOnce() -> BodyOutcome + 'static,
) -> (TaskOwner<'static>, BodySlot) {
    let operation = admitted(OperationId::from_bytes, [seed; 16]);
    let (step, slot) = Step::new(operation, b"larry.executor/v1", b"task".to_vec(), work);
    let owner = TaskOwner {
        repo: Path::new(ROOT),
        tenant,
        epoch,
        next: Rc::new(RefCell::new(Some(step))),
    };
    (owner, slot)
}

/// A task body that must never run: it marks `ran` and fails, so any reach
/// that executes it is observed, and the failure is the body's own.
fn unrun_body(ran: Rc<Cell<bool>>) -> impl FnOnce() -> BodyOutcome {
    move || {
        ran.set(true);
        Err(ExecError::Gate(RuntimeError::ClockOutOfRange {
            elapsed: Duration::ZERO,
        }))
    }
}

/// A task owner whose body must never run, with the flags that observe it:
/// `ran` is set only if the body executes, `slot` only if a result is recorded.
fn owner_with_unrun_body(
    tenant: TenantId,
    epoch: SecurityEpoch,
    seed: u8,
) -> (TaskOwner<'static>, Rc<Cell<bool>>, BodySlot) {
    let ran = Rc::new(Cell::new(false));
    let (owner, slot) = owner_of(tenant, epoch, seed, unrun_body(Rc::clone(&ran)));
    (owner, ran, slot)
}

/// A sealed report the test body returns, so a bound reach records an outcome.
fn sealed_report() -> Result<Report, Box<dyn std::error::Error>> {
    let key = lgwks_std::sign::SecretKey::from_seed([7; 32]);
    let (sealed, _) = receipt::seal(
        lgwks_std::json::json!({
            "task_id": "owner-outcome",
            "task_digest": "digest",
            "diff": null,
            "results": [],
            "denied": ["gate: no covering grant"],
        }),
        &key,
        1,
    );
    Ok(Report::parse(
        sealed.to_string().as_bytes(),
        &key.public_key(),
    )?)
}

/// Asserts a refused reach left no trace: the body never ran and no result
/// was recorded.
fn assert_body_never_ran(ran: &Rc<Cell<bool>>, slot: &BodySlot) {
    assert!(!ran.get(), "a refused reach must not run the body");
    assert!(
        slot.borrow().is_none(),
        "a refused reach must not record a body result"
    );
}

/// A body that runs to success records success, and a body that fails records
/// failure: the outcome is the body's own, never a second run or a default.
#[test]
fn a_run_body_records_its_own_success_or_failure() -> Result<(), Box<dyn std::error::Error>> {
    let tenant = admitted(TenantId::from_bytes, [5; 16]);
    let operation = admitted(OperationId::from_bytes, [5; 16]);
    let first = Cap::new(String::from("larry.first"));
    let second = Cap::new(String::from("larry.second"));
    let proof = GrantSet::empty()
        .grant(first.clone())
        .grant(second.clone())
        .issue(&[first.clone(), second.clone()])?;
    let required = [first, second];
    let report = sealed_report()?;
    let (mut owner, slot) = owner_of(tenant, SecurityEpoch::INITIAL, 5, move || Ok(report));
    assert_eq!(
        owner.dispatch_bound(
            &intent(5, tenant),
            &proof,
            &required,
            SystemTime::UNIX_EPOCH
        ),
        Ok(EffectOutcome::Succeeded { operation }),
        "a body that succeeds records success and runs once"
    );
    assert!(
        slot.borrow()
            .as_ref()
            .is_some_and(|outcome| outcome.is_ok()),
        "a body that succeeds is kept as success"
    );
    let (mut owner, slot) = owner_of(tenant, SecurityEpoch::INITIAL, 5, || {
        Err(ExecError::Gate(RuntimeError::ClockOutOfRange {
            elapsed: Duration::ZERO,
        }))
    });
    assert_eq!(
        owner.dispatch_bound(
            &intent(5, tenant),
            &proof,
            &required,
            SystemTime::UNIX_EPOCH
        ),
        Ok(EffectOutcome::Failed { operation }),
        "a body that fails records failure"
    );
    assert!(
        slot.borrow()
            .as_ref()
            .is_some_and(|outcome| outcome.is_err()),
        "a body that fails is kept as failure"
    );
    Ok(())
}

#[test]
fn sim_task_owner_refuses_a_missing_required_capability() -> Result<(), Box<dyn std::error::Error>>
{
    for seed in 0_u8..32 {
        let (proof, required) = proof_and_required(seed)?;
        let tenant = admitted(TenantId::from_bytes, [seed; 16]);
        let (mut owner, ran, slot) = owner_with_unrun_body(tenant, SecurityEpoch::INITIAL, seed);
        assert_eq!(
            owner.dispatch_bound(
                &intent(seed, tenant),
                &proof,
                &required,
                SystemTime::UNIX_EPOCH,
            ),
            Err(BindingError::NoCoveringGrant),
            "seed {seed}: the task owner must require every effect capability"
        );
        assert_body_never_ran(&ran, &slot);
    }
    Ok(())
}

#[test]
fn an_unbound_task_owner_dispatch_is_typed_and_never_runs_the_body()
-> Result<(), Box<dyn std::error::Error>> {
    let (proof, [granted, _missing]) = proof_and_required(91)?;
    let required = [granted];
    let tenant = admitted(TenantId::from_bytes, [91; 16]);
    let (mut owner, ran, slot) = owner_with_unrun_body(tenant, SecurityEpoch::INITIAL, 91);
    assert_eq!(
        owner.dispatch(
            &intent(91, tenant),
            &proof,
            &required,
            SystemTime::UNIX_EPOCH,
        ),
        Err(BindingError::UnsupportedOwner)
    );
    assert_body_never_ran(&ran, &slot);
    Ok(())
}

#[test]
fn task_owner_refuses_a_foreign_intent_tenant_before_body() -> Result<(), Box<dyn std::error::Error>>
{
    let (proof, [granted, _missing]) = proof_and_required(92)?;
    let required = [granted];
    let owner_tenant = admitted(TenantId::from_bytes, [92; 16]);
    let foreign_tenant = admitted(TenantId::from_bytes, [93; 16]);
    let (mut owner, ran, slot) = owner_with_unrun_body(owner_tenant, SecurityEpoch::INITIAL, 92);
    assert_eq!(
        owner.dispatch_bound(
            &intent(92, foreign_tenant),
            &proof,
            &required,
            SystemTime::UNIX_EPOCH,
        ),
        Err(BindingError::Changed {
            field: crate::contracts::binding::BindingField::Command,
        })
    );
    assert_body_never_ran(&ran, &slot);
    Ok(())
}

/// A reach for any other operation than the one the step was set for runs nothing and leaves
/// the step for its own, and an owner with no step set binds nothing (larry#768).
#[test]
fn a_reach_for_another_operation_runs_nothing() -> Result<(), Box<dyn std::error::Error>> {
    let (proof, [granted, _missing]) = proof_and_required(94)?;
    let required = [granted];
    let tenant = admitted(TenantId::from_bytes, [94; 16]);
    let (mut owner, ran, slot) = owner_with_unrun_body(tenant, SecurityEpoch::INITIAL, 94);
    let other = intent(95, tenant);
    assert_eq!(
        owner.dispatch_bound(&other, &proof, &required, SystemTime::UNIX_EPOCH),
        Ok(EffectOutcome::Unknown {
            operation: other.operation()
        })
    );
    assert_body_never_ran(&ran, &slot);
    let own = intent(94, tenant);
    assert_eq!(
        owner.dispatch_bound(&own, &proof, &required, SystemTime::UNIX_EPOCH),
        Ok(EffectOutcome::Failed {
            operation: own.operation()
        })
    );
    assert!(ran.get(), "its own operation still runs it");
    owner.next.borrow_mut().take();
    assert_eq!(owner.resolve(&own), Ok(None), "no step binds nothing");
    Ok(())
}

/// Drives a foreign-tenant command through a real runtime tick against a
/// `TaskOwner`: display admits it under its own grant, the bound reach refuses
/// it typed, and the body never runs.
///
/// Source: larry#461 finding 3. `cap::Auth` names no tenant or holder
/// (estate gap logicalworks-crates#1161), so Larry checks the intent tenant
/// against the owner tenant. A direct `dispatch_bound` call would also pass on
/// unpatched code paths that never consult the tenant; this sim proves the
/// refusal happens on the runtime's own reach, where the body lives.
#[test]
fn sim_a_foreign_tenant_is_refused_on_the_runtime_reach() -> Result<(), Box<dyn std::error::Error>>
{
    for seed in 0_u8..32 {
        foreign_tenant_refused_once(seed)?;
    }
    Ok(())
}

/// One seed of the runtime-reach tenant sim: display admits a foreign-tenant
/// command under its own grant, the tick's bound reach refuses it typed, and
/// the task body never runs and nothing is recorded.
fn foreign_tenant_refused_once(seed: u8) -> Result<(), Box<dyn std::error::Error>> {
    // Identity bytes are never all zero: the fence refuses a zero run,
    // tenant or operation as uninitialised before the owner is reached.
    let owner_byte = seed.wrapping_add(1);
    let foreign_byte = seed.wrapping_add(129);
    let owner_tenant = admitted(TenantId::from_bytes, [owner_byte; 16]);
    let foreign_tenant = admitted(TenantId::from_bytes, [foreign_byte; 16]);
    let epoch = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(1_700_000_000_u64 + u64::from(seed)))
        .ok_or("fixture epoch overflow")?;
    let valid_until = epoch
        .checked_add(Duration::from_secs(3_600))
        .ok_or("fixture validity overflow")?;
    let scopes: BTreeSet<Scope> = [Scope::FileRead, Scope::ProcessSpawn]
        .iter()
        .copied()
        .collect();
    let settings = RuntimeSettings::with_defaults(
        PolicySnapshot::new(1, scopes.clone()),
        CapabilitySnapshot::new(scopes.clone()),
        ValiditySnapshot::new(valid_until),
        BudgetUnit::Requests,
        100,
    );
    let owner_epoch = settings.security_epoch;
    let clock = Clock::virtual_at(epoch.duration_since(SystemTime::UNIX_EPOCH)?);
    let (owner, ran, slot) = owner_with_unrun_body(owner_tenant, owner_epoch, owner_byte);
    let mut runtime: Runtime<FoldProjection, _> = Runtime::new(settings, owner, clock)?;
    let operation = admitted(OperationId::from_bytes, [owner_byte; 16]);
    let proposal = WorkProposal::new(
        admitted(RunId::from_bytes, [owner_byte; 16]),
        foreign_tenant,
        operation,
        scopes.clone(),
        1,
        BudgetUnit::Requests,
        ReconciliationStrategy::Queryable,
    );
    let payload = lgwks_std::json::to_vec(&proposal)?;
    let command_id = admitted(CommandId::from_bytes, [owner_byte; 16]);
    let command = Command::new(
        command_id,
        foreign_tenant,
        Vec::new(),
        CommandContent::new(CommandKind::Submit, payload.into_boxed_slice()),
    )?;
    let holder = admitted(WorkerId::from_bytes, [7; 16]);
    let grant = Grant::new(
        foreign_tenant,
        holder,
        scopes,
        Budget::new(1, BudgetUnit::Requests),
        valid_until,
        0,
    )?;
    let shown = runtime.display(&command, holder, &[grant])?;
    let offer = ProtocolOffer::new(
        foreign_tenant,
        runtime.settings().protocol_range(),
        BTreeSet::from([ProtocolCapability::SubmitCommand]),
        true,
        false,
    );
    runtime.submit_protocol(&offer, command, Some(shown))?;
    let report = runtime.tick()?;
    assert!(
        report.outcomes().is_empty(),
        "seed {seed}: a foreign tenant records no outcome"
    );
    let refused = report.refused();
    assert_eq!(
        refused.len(),
        1,
        "seed {seed}: a foreign tenant is exactly one typed refusal"
    );
    // The owner's typed refusal propagates through the reduce that reached
    // it, so the report keys it by the command it refused, not the effect.
    assert!(
        matches!(
            refused.first(),
            Some((TickItem::Command(refused_id), RuntimeError::Binding(
                BindingError::Changed {
                    field: BindingField::Command,
                }
            ))) if *refused_id == command_id
        ),
        "seed {seed}: the refusal names the tenant change, got {refused:?}"
    );
    assert_body_never_ran(&ran, &slot);
    Ok(())
}
