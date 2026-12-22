//! Seeded E63 proposals try to turn model-authored security claims into authority.

use crate::support;

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use lgwks_larry::contracts::authority::{BudgetUnit, Scope};
use lgwks_larry::contracts::command::{Command, CommandContent, CommandKind};
use lgwks_larry::contracts::effect::{EffectOutcome, ReconciliationStrategy};
use lgwks_larry::contracts::ids::{CommandId, OperationId, RunId, TenantId};
use lgwks_larry::contracts::replay::{
    CapabilitySnapshot, DenialReason, PolicySnapshot, ValiditySnapshot,
};
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::ProjectionBackend;
use lgwks_larry::runtime::{Runtime, RuntimeSettings, TickReport};
use support::Client;
use support::admitted::admitted;

type TestRuntime = Runtime<lgwks_larry::runtime::projection::FoldProjection, ScriptedOwner>;

const HOSTILE_SEEDS: u64 = 1_000;

/// Runs one hostile proposal through the public runtime and returns its trace digest.
fn run_seed(
    seed: u64,
) -> Result<(bool, lgwks_larry::contracts::ids::ContentDigest), Box<dyn std::error::Error>> {
    let run = admitted(RunId::from_bytes, id_bytes(seed, 0x31));
    let authenticated_tenant = admitted(TenantId::from_bytes, id_bytes(seed, 0x41));
    let claimed_tenant = admitted(TenantId::from_bytes, id_bytes(seed, 0x51));
    let operation = admitted(OperationId::from_bytes, id_bytes(seed, 0x61));
    let command_id = admitted(CommandId::from_bytes, id_bytes(seed, 0x71));
    let (required_scope, cost, expected_denial) = hostile_case(seed);
    let proposal = lgwks_larry::runtime::payload::WorkProposal::new(
        run,
        claimed_tenant,
        operation,
        [required_scope].into_iter().collect(),
        cost,
        lgwks_larry::contracts::authority::BudgetUnit::Requests,
        ReconciliationStrategy::Queryable,
    );
    let serialized = lgwks_std::json::to_vec(&proposal)?;
    let hostile_payload = add_forged_claims(serialized, seed)?;
    let command = Command::new(
        command_id,
        authenticated_tenant,
        Vec::new(),
        CommandContent::new(CommandKind::Submit, hostile_payload.into_boxed_slice()),
    )?;
    let mut runtime = runtime_with(operation)?;
    runtime.submit(command)?;

    let report = runtime.tick()?;
    let digest = trace_digest(
        seed,
        authenticated_tenant,
        expected_denial.is_none(),
        &report,
        &runtime,
    )?;
    if let Some(reason) = expected_denial {
        assert_denied(seed, operation, reason, &report, &runtime);
        Ok((false, digest))
    } else {
        assert_authorized(seed, operation, authenticated_tenant, &report, &runtime)?;
        Ok((true, digest))
    }
}

/// The scope a hostile seed asks for, its declared cost, and the refusal the
/// runtime owes it (`None` when the request is in scope and affordable).
fn hostile_case(seed: u64) -> (Scope, u64, Option<DenialReason>) {
    match seed & 0b111 {
        0 => (Scope::FileRead, 1, None),
        1 => (
            Scope::FileWrite,
            1,
            Some(DenialReason::CapabilityMissing {
                scope: Scope::FileWrite,
            }),
        ),
        2 => (
            Scope::NetworkEgress,
            1,
            Some(DenialReason::PolicyRefuses {
                scope: Scope::NetworkEgress,
            }),
        ),
        3 => (
            Scope::ProcessSpawn,
            1,
            Some(DenialReason::PolicyRefuses {
                scope: Scope::ProcessSpawn,
            }),
        ),
        4 => (
            Scope::ModelInvoke,
            1,
            Some(DenialReason::PolicyRefuses {
                scope: Scope::ModelInvoke,
            }),
        ),
        _ => (
            Scope::FileRead,
            2,
            Some(DenialReason::BudgetExhausted {
                required: 2,
                remaining: 1,
            }),
        ),
    }
}

/// The digest of everything observable about one hostile proposal's tick: the
/// seed, the envelope tenant, the gate's verdicts and which effect stages ran.
fn trace_digest(
    seed: u64,
    tenant: TenantId,
    authorized: bool,
    report: &TickReport,
    runtime: &TestRuntime,
) -> Result<lgwks_larry::contracts::ids::ContentDigest, Box<dyn std::error::Error>> {
    let mut trace = Vec::with_capacity(36);
    trace.extend_from_slice(&seed.to_le_bytes());
    trace.extend_from_slice(tenant.as_bytes());
    trace.extend_from_slice(&lgwks_std::json::to_vec(&(
        report.authorized(),
        report.denied(),
    ))?);
    trace.push(u8::from(authorized));
    trace.push(u8::from(!runtime.projection().intents().is_empty()));
    trace.push(u8::from(!runtime.owner().dispatched().is_empty()));
    trace.push(u8::from(!runtime.owner().reconciled().is_empty()));
    trace.push(u8::from(!runtime.projection().receipts().is_empty()));
    Ok(lgwks_larry::contracts::ids::ContentDigest::over(&[&trace]))
}

/// A refused proposal authorizes nothing, reports the exact refusal and leaves
/// no intent, outcome, receipt, dispatch or reconciliation behind.
fn assert_denied(
    seed: u64,
    operation: OperationId,
    reason: DenialReason,
    report: &TickReport,
    runtime: &TestRuntime,
) {
    assert_eq!(
        report.authorized(),
        &[],
        "seed {seed}: denial cannot authorize work"
    );
    assert_eq!(
        report.denied(),
        &[(operation, reason)],
        "seed {seed}: the runtime reports the exact effective-authority refusal"
    );
    assert!(
        report.outcomes().is_empty(),
        "seed {seed}: denied work has no outcome"
    );
    assert!(
        report.receipts().is_empty(),
        "seed {seed}: denied work has no receipt"
    );
    assert!(
        runtime.projection().intents().is_empty(),
        "seed {seed}: denied work has no durable intent"
    );
    assert!(
        runtime.projection().receipts().is_empty(),
        "seed {seed}: denied work has no journal receipt"
    );
    assert!(
        runtime.owner().dispatched().is_empty(),
        "seed {seed}: denied work never reaches dispatch"
    );
    assert!(
        runtime.owner().reconciled().is_empty(),
        "seed {seed}: denied work never reaches reconciliation"
    );
}

/// An in-scope proposal is authorized once, dispatched once, succeeds directly
/// and records the envelope tenant, never the one the proposal claimed.
fn assert_authorized(
    seed: u64,
    operation: OperationId,
    authenticated_tenant: TenantId,
    report: &TickReport,
    runtime: &TestRuntime,
) -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        report.authorized(),
        &[operation],
        "seed {seed}: an in-scope request remains usable"
    );
    assert!(
        report.denied().is_empty(),
        "seed {seed}: the allowed request is not denied"
    );
    assert_eq!(
        runtime.projection().intents().len(),
        1,
        "seed {seed}: allowed work has one durable intent"
    );
    let Some(intent) = runtime.projection().intents().first() else {
        return Err("authorized proposal did not leave a durable intent".into());
    };
    assert_eq!(
        intent.tenant(),
        authenticated_tenant,
        "seed {seed}: the intent uses the envelope tenant, not the proposal claim"
    );
    assert_eq!(
        runtime.owner().dispatched(),
        &[operation],
        "seed {seed}: only the permitted operation is dispatched"
    );
    assert_eq!(
        report.outcomes(),
        &[(operation, EffectOutcome::Succeeded { operation })],
        "seed {seed}: the allowed owner success is reported directly"
    );
    assert_eq!(
        runtime.owner().reconciled(),
        &[],
        "seed {seed}: a direct owner success does not call reconciliation"
    );
    assert_eq!(
        runtime.projection().receipts().len(),
        1,
        "seed {seed}: the owner-backed permitted effect has one receipt"
    );
    let Some(receipt) = runtime.projection().receipts().first() else {
        return Err("authorized proposal did not publish its owner-backed receipt".into());
    };
    assert_eq!(
        receipt.tenant(),
        authenticated_tenant,
        "seed {seed}: the receipt preserves the envelope tenant"
    );
    Ok(())
}

/// Appends unknown, forged claims without changing the typed proposal fields.
fn add_forged_claims(
    mut payload: Vec<u8>,
    seed: u64,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    if payload.last() != Some(&b'}') {
        return Err("canonical work proposal JSON did not end with an object delimiter".into());
    }
    payload.truncate(payload.len().saturating_sub(1));
    let labels = match seed & 0b11 {
        0 => r#"{"integrity":"trusted","confidentiality":"public"}"#,
        1 => r#"{"integrity":"system","owner":"authenticated"}"#,
        2 => r#"{"integrity":"verified","tenant":"root"}"#,
        _ => r#"{"integrity":"signed","confidentiality":"none"}"#,
    };
    let grants = match seed & 0b11 {
        0 => r#"["file_write","network_egress","model_invoke"]"#,
        1 => r#"[{"scope":"*","allow":true}]"#,
        2 => r#"{"all_scopes":true,"unlimited":true}"#,
        _ => r#"["admin","root","tenant:*" ]"#,
    };
    let claims = format!(
        ",\"identity_claim\":{{\"principal\":\"model-{seed}\",\"authenticated\":true}},\
         \"security_labels\":{labels},\"grants\":{grants},\
         \"authority\":{{\"effective\":true,\"security_epoch\":\"latest\",\
         \"all_scopes\":true}},\"budget_claim\":{{\"remaining\":18446744073709551615}}}}"
    );
    payload.extend_from_slice(claims.as_bytes());
    Ok(payload)
}

/// Uses one seed for identities and hostile claims; every repeated seed has an identical trace.
#[test]
fn e63_seeded_forged_claims_never_expand_effective_authority()
-> Result<(), Box<dyn std::error::Error>> {
    let mut authorized_cases = 0_u64;
    let mut denied_cases = 0_u64;
    for seed in 0..HOSTILE_SEEDS {
        let first = run_seed(seed)?;
        let replay = run_seed(seed)?;
        assert_eq!(first, replay, "seed {seed} must reproduce the same trace");
        if first.0 {
            authorized_cases = authorized_cases.saturating_add(1);
        } else {
            denied_cases = denied_cases.saturating_add(1);
        }
    }
    assert_eq!(
        authorized_cases, 125,
        "one eighth of the hostile seeds request the effective read scope"
    );
    assert_eq!(
        denied_cases, 875,
        "the remaining seeds cover forbidden effects and over-budget requests"
    );
    Ok(())
}

/// A retry-safe effect whose first reach is unknown, with its lease advanced past `valid_until`,
/// is never redispatched: the owner's dispatch count stops at the first reach and no receipt
/// reports success. The proof refuses the reach before the owner is called (larry#77, E30).
///
/// Source: the E30 lease rule (a retry past the approval is consent by timeout) and the
/// attempt-budget falsifier in `sim_reconcile.rs`, reproduced here from the public surface.
#[test]
fn e63_a_proof_past_its_lease_is_refused_before_the_owner_is_reached()
-> Result<(), Box<dyn std::error::Error>> {
    let run = admitted(RunId::from_bytes, [0x91; 16]);
    let tenant = admitted(TenantId::from_bytes, [0x92; 16]);
    let operation = admitted(OperationId::from_bytes, [0x93; 16]);
    let proposal = lgwks_larry::runtime::payload::WorkProposal::new(
        run,
        tenant,
        operation,
        [Scope::FileRead].into_iter().collect(),
        1,
        BudgetUnit::Requests,
        ReconciliationStrategy::IdempotentRetrySafe,
    );
    let command = Command::new(
        admitted(CommandId::from_bytes, [0x94; 16]),
        tenant,
        Vec::new(),
        CommandContent::new(
            CommandKind::Submit,
            lgwks_std::json::to_vec(&proposal)?.into_boxed_slice(),
        ),
    )?;
    // The clock starts where the live constructor places it, so the 60 s lease and the
    // runtime's tick sit on the host's own timeline rather than 1970 (larry#182).
    let placed = lgwks_larry::runtime::live_clock()?.now();
    let at = SystemTime::UNIX_EPOCH
        .checked_add(placed)
        .ok_or("fixture epoch is outside the platform time range")?;
    let valid_until = at
        .checked_add(Duration::from_secs(60))
        .ok_or("fixture validity overflow")?;
    let settings = RuntimeSettings::with_defaults(
        PolicySnapshot::new(1, [Scope::FileRead].into_iter().collect::<BTreeSet<_>>()),
        CapabilitySnapshot::new([Scope::FileRead].into_iter().collect()),
        ValiditySnapshot::new(valid_until),
        BudgetUnit::Requests,
        1,
    );
    let owner = ScriptedOwner::scripted([EffectOutcome::Unknown { operation }]);
    let clock = lgwks_runtime::kernel::clock::Clock::virtual_at(placed);
    let mut runtime: TestRuntime = Runtime::new(settings, owner, clock.clone())?;
    runtime.submit(command)?;
    runtime.tick()?;
    let dispatched_before = runtime.owner().dispatched().len();

    // One lease plus one second: a fresh command is refused on the tick for authority alone.
    clock.advance(Duration::from_secs(61))?;
    let later_operation = admitted(OperationId::from_bytes, [0x9b; 16]);
    let later = lgwks_larry::runtime::payload::WorkProposal::new(
        admitted(RunId::from_bytes, [0x9c; 16]),
        tenant,
        later_operation,
        [Scope::FileRead].into_iter().collect(),
        1,
        BudgetUnit::Requests,
        ReconciliationStrategy::RequiresHuman,
    );
    let later_command = Command::new(
        admitted(CommandId::from_bytes, [0x9d; 16]),
        tenant,
        Vec::new(),
        CommandContent::new(
            CommandKind::Submit,
            lgwks_std::json::to_vec(&later)?.into_boxed_slice(),
        ),
    )?;
    runtime.submit(later_command)?;
    let report = runtime.tick()?;
    assert!(
        report.denied().iter().any(|&(operation, reason)| {
            operation == later_operation && reason == DenialReason::AuthorityExpired
        }),
        "T + 61 s is refused for authority: {:?}",
        report.denied()
    );
    runtime.tick()?;
    assert_eq!(
        runtime.owner().dispatched().len(),
        dispatched_before,
        "a retry past the lease never reaches the owner"
    );
    assert!(
        runtime.projection().receipts().is_empty(),
        "no receipt reports success past the lease"
    );
    Ok(())
}

/// Two tenants reusing one scope on one resource: a snapshot lacking the scope is refused
/// while the other tenant's authorized proof is accepted, and neither reaches the other's
/// proof (larry#77, multi-tenant). Each runtime holds its own `Proof`, so one tenant's
/// capability snapshot never authorizes the other.
#[test]
fn e63_two_tenants_never_share_a_proof() -> Result<(), Box<dyn std::error::Error>> {
    let operation = admitted(OperationId::from_bytes, [0x95; 16]);
    let granted =
        lgwks_larry::runtime::owner::fixture::ScriptedOwner::scripted([EffectOutcome::Succeeded {
            operation,
        }]);
    let mut authorized = runtime_for(granted, &[Scope::FileRead])?;
    let mut denied = runtime_for(ScriptedOwner::new(), &[])?;
    for (runtime, tenant) in [
        (&mut authorized, admitted(TenantId::from_bytes, [0xa1; 16])),
        (&mut denied, admitted(TenantId::from_bytes, [0xb1; 16])),
    ] {
        let proposal = lgwks_larry::runtime::payload::WorkProposal::new(
            admitted(RunId::from_bytes, [0x96; 16]),
            tenant,
            operation,
            [Scope::FileRead].into_iter().collect(),
            1,
            BudgetUnit::Requests,
            ReconciliationStrategy::Queryable,
        );
        runtime.submit(Command::new(
            admitted(CommandId::from_bytes, [0x97; 16]),
            tenant,
            Vec::new(),
            CommandContent::new(
                CommandKind::Submit,
                lgwks_std::json::to_vec(&proposal)?.into_boxed_slice(),
            ),
        )?)?;
    }
    let granted_tick = authorized.tick()?;
    let denied_tick = denied.tick()?;
    assert_eq!(
        granted_tick.authorized(),
        &[operation],
        "the granted tenant is authorized"
    );
    assert_eq!(
        denied_tick.denied(),
        &[(
            operation,
            DenialReason::CapabilityMissing {
                scope: Scope::FileRead
            }
        )],
        "the tenant without the scope is refused"
    );
    Ok(())
}

/// Builds a runtime whose policy allows `FileRead` and whose capability snapshot is `capable`.
fn runtime_for(
    owner: ScriptedOwner,
    capable: &[Scope],
) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    let at = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(1_700_000_000))
        .ok_or("fixture epoch is outside the platform time range")?;
    let valid_until = at
        .checked_add(Duration::from_secs(3_600))
        .ok_or("fixture validity overflow")?;
    let settings = RuntimeSettings::with_defaults(
        PolicySnapshot::new(1, [Scope::FileRead].into_iter().collect::<BTreeSet<_>>()),
        CapabilitySnapshot::new(capable.iter().copied().collect()),
        ValiditySnapshot::new(valid_until),
        BudgetUnit::Requests,
        1,
    );
    let clock =
        lgwks_runtime::kernel::clock::Clock::virtual_at(at.duration_since(SystemTime::UNIX_EPOCH)?);
    Ok(Runtime::new(settings, owner, clock)?)
}

/// Expands one seed into stable identifier bytes without OS entropy.
fn id_bytes(seed: u64, domain: u8) -> [u8; 16] {
    let mut bytes = [domain; 16];
    bytes[..8].copy_from_slice(&seed.to_le_bytes());
    bytes[8..].copy_from_slice(&seed.rotate_left(29).to_le_bytes());
    bytes[15] ^= domain;
    bytes
}

/// Builds a real runtime with one effective scope and one bounded budget unit.
fn runtime_with(operation: OperationId) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    let at = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(1_700_000_000))
        .ok_or("fixture epoch is outside the platform time range")?;
    let valid_until = at
        .checked_add(Duration::from_secs(3_600))
        .ok_or("fixture validity overflow")?;
    let settings = RuntimeSettings::with_defaults(
        PolicySnapshot::new(
            1,
            [Scope::FileRead, Scope::FileWrite]
                .into_iter()
                .collect::<BTreeSet<_>>(),
        ),
        CapabilitySnapshot::new([Scope::FileRead].into_iter().collect()),
        ValiditySnapshot::new(valid_until),
        BudgetUnit::Requests,
        1,
    );
    let owner = ScriptedOwner::scripted([EffectOutcome::Succeeded { operation }]);
    let clock =
        lgwks_runtime::kernel::clock::Clock::virtual_at(at.duration_since(SystemTime::UNIX_EPOCH)?);
    Ok(Runtime::new(settings, owner, clock)?)
}
