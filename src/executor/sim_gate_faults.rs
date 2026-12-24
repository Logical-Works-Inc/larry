//! Adversarial fault injection at the gate (larry#575): every spelling of the host's fence
//! action, every denial reason a real tick records, and the task owner's refusal to run its body
//! twice. Each answer is asserted as its exact typed value or line.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use crate::contracts::authority::{BudgetUnit, Scope, SecurityEpoch};
use crate::contracts::binding::{BindingError, BindingField, ResolvedEffect};
use crate::contracts::command::{Command, CommandContent, CommandKind};
use crate::contracts::effect::{EffectIntent, EffectOutcome, ReconciliationStrategy};
use crate::contracts::error::OrderingError;
use crate::contracts::ids::{CommandId, EffectId, OperationId, RunId, TenantId, WorkerId};
use crate::contracts::replay::{CapabilitySnapshot, PolicySnapshot, ValiditySnapshot};
use crate::runtime::error::RuntimeError;
use crate::runtime::owner::EffectOwner;
use crate::runtime::payload::WorkProposal;
use crate::runtime::projection::FoldProjection;
use crate::runtime::protocol::{ProtocolCapability, ProtocolOffer};
use crate::runtime::{Runtime, RuntimeSettings};
use lgwks_macros::Error;
use lgwks_runtime::kernel::cap::{Auth, Cap};
use lgwks_runtime::kernel::clock::Clock;
use lgwks_runtime::kernel::gate::GrantSet;
use lgwks_std::seeded::Seeded;

use super::super::owner::{Step, TaskOwner};
use crate::admitted::admitted;
use crate::executor::fence_control::{FenceControl, read, report_line};
use crate::executor::receipt::seeded_key;
use crate::executor::sim_tree::ROOT;
use crate::executor::{ExecError, Report};

/// What every simulation here returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The instant the scenarios run at, in seconds since 1970.
const NOW: u64 = 1_700_000_000;

/// What the host's fence action reads as, spelled for comparison.
fn spelled(value: Option<&str>) -> String {
    let owned = value.map(str::to_owned);
    let environment = move |name: &str| owned.clone().filter(|_| name == "LARRY_FENCE_CONTROL");
    match read(&environment) {
        Ok(None) => "none".to_owned(),
        Ok(Some(FenceControl::Revoke)) => "revoke".to_owned(),
        Ok(Some(FenceControl::RevokeAfter(commands))) => format!("revoke after {commands}"),
        Ok(Some(FenceControl::RevokeModel(calls))) => format!("revoke model call {calls}"),
        Ok(Some(FenceControl::RevokeBefore(measures))) => format!("revoke before {measures}"),
        Ok(Some(FenceControl::Advance)) => "advance".to_owned(),
        Ok(Some(FenceControl::Authenticate(epoch))) => format!("authenticate {}", epoch.value()),
        Err(ExecError::BadFenceControl { value, cause }) => format!("refused {value:?}: {cause}"),
        Err(other) => format!("another error: {other}"),
    }
}

/// Every spelling the host may set: the empty argument of revoke and advance is accepted, and
/// anything else fails closed naming the value and the cause (CWE-20, larry#215, ADR 0121).
#[test]
fn sim_every_spelling_of_the_fence_action_reads_or_fails_closed() {
    const EXPECTED: &str = "expected revoke, advance, revoke-after:<commands>, revoke-model:<calls>, revoke-before:<measures> or authenticate:<epoch>";
    // A withdrawal that counts effects needs its count: an empty one and none are refused.
    for kind in ["revoke-before", "revoke-model", "revoke-after"] {
        let empty = format!("{kind}:");
        assert_eq!(
            spelled(Some(&empty)),
            format!("refused {empty:?}: cannot parse integer from empty string")
        );
        assert_eq!(spelled(Some(kind)), format!("refused {kind:?}: {EXPECTED}"));
    }
    for (value, want) in [
        ("revoke-before:7", "revoke before 7".to_owned()),
        ("revoke-model:63", "revoke model call 63".to_owned()),
        ("revoke-after:0", "revoke after 0".to_owned()),
        ("revoke-after:16", "revoke after 16".to_owned()),
        (
            "revoke-after:-1",
            "refused \"revoke-after:-1\": invalid digit found in string".to_owned(),
        ),
        ("revoke", "revoke".to_owned()),
        ("advance", "advance".to_owned()),
        ("revoke:", "revoke".to_owned()),
        ("advance:", "advance".to_owned()),
        ("authenticate:0", "authenticate 0".to_owned()),
        ("", format!("refused \"\": {EXPECTED}")),
        ("Revoke", format!("refused \"Revoke\": {EXPECTED}")),
        ("revoke:now", format!("refused \"revoke:now\": {EXPECTED}")),
        ("pause:1", format!("refused \"pause:1\": {EXPECTED}")),
        (
            "authenticate:-1",
            "refused \"authenticate:-1\": invalid digit found in string".to_owned(),
        ),
        (
            "authenticate:",
            "refused \"authenticate:\": cannot parse integer from empty string".to_owned(),
        ),
        (
            "authenticate:18446744073709551616",
            "refused \"authenticate:18446744073709551616\": number too large to fit in target type"
                .to_owned(),
        ),
    ] {
        assert_eq!(spelled(Some(value)), want, "{value:?}");
    }
    assert_eq!(spelled(None), "none", "an unset action applies nothing");
}

/// One admission the gate must deny: what the policy and the capabilities cover, how long the
/// authority lasts, how much budget is left and in what unit the proposal asks.
struct Denial {
    /// Scopes the policy allows.
    policy: &'static [Scope],
    /// Scopes a capability covers.
    capabilities: &'static [Scope],
    /// The instant the authority ends, in seconds since 1970.
    valid_until: u64,
    /// Requests left in the budget.
    budget: u64,
    /// The unit the proposal asks in.
    unit: BudgetUnit,
}

/// Why one denial scenario could not be driven to its tick.
#[derive(Debug, Error)]
enum DenialSimError {
    /// A fixture instant left the range an instant holds.
    #[error("a fixture instant overflowed")]
    Overflow,
    /// The proposal could not be encoded.
    #[error("the proposal was not encoded: {0}")]
    Encode(#[from] lgwks_std::json::Error),
    /// The command was refused before submission.
    #[error("the command was refused: {0}")]
    Command(#[from] OrderingError),
    /// The runtime refused a step.
    #[error("the runtime refused: {0}")]
    Runtime(#[from] RuntimeError),
}

/// The denial line a real tick over `case` records.
fn denied_line(case: &Denial) -> Result<String, DenialSimError> {
    let scopes = |list: &[Scope]| -> BTreeSet<Scope> { list.iter().copied().collect() };
    let valid_until = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(case.valid_until))
        .ok_or(DenialSimError::Overflow)?;
    let settings = RuntimeSettings::with_defaults(
        PolicySnapshot::new(1, scopes(case.policy)),
        CapabilitySnapshot::new(scopes(case.capabilities)),
        ValiditySnapshot::new(valid_until),
        BudgetUnit::Requests,
        case.budget,
    );
    let tenant = admitted(TenantId::from_bytes, [9; 16]);
    let clock = Clock::virtual_at(Duration::from_secs(NOW));
    let mut runtime: Runtime<FoldProjection, _> = Runtime::new(settings, Unseen, clock)?;
    let proposal = WorkProposal::new(
        admitted(RunId::from_bytes, [9; 16]),
        tenant,
        admitted(OperationId::from_bytes, [9; 16]),
        scopes(&[Scope::FileWrite]),
        1,
        case.unit,
        ReconciliationStrategy::RequiresHuman,
    );
    let command = Command::new(
        admitted(CommandId::from_bytes, [9; 16]),
        tenant,
        Vec::new(),
        CommandContent::new(
            CommandKind::Submit,
            lgwks_std::json::to_vec(&proposal)?.into_boxed_slice(),
        ),
    )?;
    let principal = runtime
        .principal_issuer()
        .map_err(RuntimeError::from)?
        .authenticate(tenant, admitted(WorkerId::from_bytes, [7; 16]));
    let offer = ProtocolOffer::new(
        tenant,
        runtime.settings().protocol_range(),
        BTreeSet::from([ProtocolCapability::SubmitCommand]),
        true,
        false,
    )
    .authenticated(principal);
    runtime.submit_protocol(&offer, command, None)?;
    let tick = runtime.tick()?;
    assert!(tick.authorized().is_empty(), "a denied command ran");
    Ok(report_line(&tick))
}

/// An owner that binds no target, so a command needs no display, and that a denied command
/// never reaches: every reach is refused.
struct Unseen;

impl EffectOwner for Unseen {
    fn resolve(&mut self, _intent: &EffectIntent) -> Result<Option<ResolvedEffect>, BindingError> {
        Ok(None)
    }

    fn dispatch(
        &mut self,
        _intent: &EffectIntent,
        _authority: &Auth,
        _required: &[Cap],
        _at: SystemTime,
    ) -> Result<EffectOutcome, BindingError> {
        Err(BindingError::UnsupportedOwner)
    }

    fn reconcile(&mut self, intent: &EffectIntent, _at: SystemTime) -> EffectOutcome {
        EffectOutcome::Unknown {
            operation: intent.operation(),
        }
    }
}

/// Every reason a tick records for running nothing is sealed as its own line naming the scope,
/// never a bare denial (CWE-778, larry#215, ADR 0121).
#[test]
fn sim_every_recorded_denial_reason_is_one_named_line() -> TestResult {
    const BOTH: &[Scope] = &[Scope::FileRead, Scope::FileWrite];
    const READ: &[Scope] = &[Scope::FileRead];
    let allowed = || Denial {
        policy: BOTH,
        capabilities: BOTH,
        valid_until: NOW + 3_600,
        budget: 10,
        unit: BudgetUnit::Requests,
    };
    for (case, want) in [
        (
            Denial {
                policy: READ,
                ..allowed()
            },
            "gate: policy_refuses: file.write",
        ),
        (
            Denial {
                capabilities: READ,
                ..allowed()
            },
            "gate: capability_missing: file.write",
        ),
        (
            Denial {
                valid_until: NOW - 3_600,
                ..allowed()
            },
            "gate: authority_expired",
        ),
        (
            Denial {
                budget: 0,
                ..allowed()
            },
            "gate: budget_exhausted",
        ),
        (
            Denial {
                unit: BudgetUnit::Tokens,
                ..allowed()
            },
            "gate: unit_mismatch",
        ),
    ] {
        assert_eq!(denied_line(&case)?, want);
    }
    Ok(())
}

/// An intent the task owner is asked about, its identity drawn from one byte.
fn intent(byte: u8, tenant: TenantId) -> EffectIntent {
    EffectIntent::new(
        admitted(EffectId::from_bytes, [byte; 16]),
        admitted(OperationId::from_bytes, [byte; 16]),
        admitted(RunId::from_bytes, [byte; 16]),
        tenant,
        ReconciliationStrategy::RequiresHuman,
        SecurityEpoch::INITIAL,
    )
}

/// A task body that counts its runs and succeeds or fails as asked. One closure type serves
/// every owner here, so one instantiation of the owner is driven through every arm.
fn body(succeeds: bool, runs: Rc<Cell<u32>>) -> impl FnOnce() -> Result<Report, ExecError> {
    move || {
        runs.set(runs.get().saturating_add(1));
        if !succeeds {
            return Err(ExecError::PathUnset);
        }
        let key = seeded_key(&mut Seeded::from_seed(0x5EED_0000_0000_0061));
        Ok(Report::sealed(lgwks_std::json::json!({}), &key, 1))
    }
}

/// The task body runs at most once and only for its own tenant: a foreign tenant is refused
/// with nothing run, the first reach records success or failure as the body answered, and a
/// second reach, a reach with no body left and a reconciliation each answer unknown, never a
/// second run or an invented success (CWE-639, CWE-837, larry#76).
#[test]
fn sim_a_task_body_never_runs_twice_and_unseen_reaches_are_unknown() -> TestResult {
    let tenant = admitted(TenantId::from_bytes, [4; 16]);
    let granted = Cap::new(String::from("larry.owner"));
    let proof = GrantSet::empty()
        .grant(granted.clone())
        .issue(std::slice::from_ref(&granted))?;
    let required = [granted];
    let at = SystemTime::UNIX_EPOCH;
    for succeeds in [true, false] {
        let runs = Rc::new(Cell::new(0_u32));
        let asked = intent(4, tenant);
        let (step, slot) = Step::new(
            asked.operation(),
            b"larry.executor/v1",
            b"task".to_vec(),
            body(succeeds, Rc::clone(&runs)),
        );
        let mut owner = TaskOwner {
            repo: Path::new(ROOT),
            tenant,
            epoch: SecurityEpoch::INITIAL,
            next: Rc::new(RefCell::new(Some(step))),
        };
        let operation = asked.operation();
        let unknown = EffectOutcome::Unknown { operation };
        assert_eq!(
            owner.dispatch_bound(
                &intent(4, admitted(TenantId::from_bytes, [5; 16])),
                &proof,
                &required,
                at
            ),
            Err(BindingError::Changed {
                field: BindingField::Command
            })
        );
        assert_eq!(runs.get(), 0, "a foreign tenant runs nothing");
        let finished = if succeeds {
            EffectOutcome::Succeeded { operation }
        } else {
            EffectOutcome::Failed { operation }
        };
        assert_eq!(
            owner.dispatch_bound(&asked, &proof, &required, at),
            Ok(finished)
        );
        assert_eq!(
            slot.borrow().as_ref().map(Result::is_ok),
            Some(succeeds),
            "the body's own answer is kept"
        );
        assert_eq!(
            owner.dispatch_bound(&asked, &proof, &required, at),
            Ok(unknown)
        );
        slot.borrow_mut().take();
        assert_eq!(
            owner.dispatch_bound(&asked, &proof, &required, at),
            Ok(unknown),
            "with no body left there is nothing to run"
        );
        assert_eq!(owner.reconcile(&asked, at), unknown);
        assert!(owner.resolve(&asked)?.is_some(), "a real folder binds");
        assert_eq!(runs.get(), 1, "the body ran once");
        assert!(slot.borrow().is_none(), "no second result was recorded");
    }
    Ok(())
}

/// A repository path nothing can resolve has no identity, so the owner refuses it typed on
/// every call and nothing runs; it is never bound by its raw bytes (CWE-59, larry#496).
#[test]
fn an_unresolvable_repo_path_is_a_binding_error_and_nothing_runs() {
    let tenant = admitted(TenantId::from_bytes, [6; 16]);
    let runs = Rc::new(Cell::new(0_u32));
    let asked = intent(6, tenant);
    let (step, _slot) = Step::new(
        asked.operation(),
        b"larry.executor/v1",
        b"task".to_vec(),
        body(false, Rc::clone(&runs)),
    );
    let mut owner = TaskOwner {
        repo: Path::new("/larry/no/such/repository"),
        tenant,
        epoch: SecurityEpoch::new(3),
        next: Rc::new(RefCell::new(Some(step))),
    };
    let refused = Err(BindingError::Unresolved {
        field: BindingField::Resource,
        kind: std::io::ErrorKind::NotFound,
    });
    for call in 0..2 {
        assert_eq!(owner.resolve(&asked), refused, "call {call}");
    }
    // The refusal is one line that names the field and the cause, and no path (ADR 0176).
    assert_eq!(
        owner.resolve(&asked).map_err(|error| error.to_string()),
        Err(
            "display field Resource could not be resolved (entity not found); nothing was bound"
                .to_owned()
        )
    );
    assert_eq!(runs.get(), 0, "nothing ran");
}
