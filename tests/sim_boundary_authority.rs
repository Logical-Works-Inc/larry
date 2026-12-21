//! larry#477: the authority behind a bound effect is judged at the effect
//! boundary, against its holder, its typed cost and the current policy.
//!
//! The runtime is real; the owner is the deterministic atomic double. Every
//! journey runs two tenants, and the seed fixes identity, time and order.
//! Sources: CWE-863 (incorrect authorization), CWE-639 (a caller presenting
//! another principal's record), NIST SP 800-207 section 2.1 (authorize each
//! access, again at use), RFC 9562 sections 5.9 and 5.10 (reserved UUIDs).

/// Fixture identifiers (larry#480).
#[path = "support/admitted.rs"]
mod admitted;
/// The atomic-compare-and-dispatch owner double and its helpers.
#[path = "support/atomic.rs"]
mod atomic;

use std::collections::BTreeSet;
use std::io::Write;
use std::time::{Duration, SystemTime};

use admitted::admitted;
use atomic::AtomicOwner;
use lgwks_larry::contracts::authority::{Budget, BudgetUnit, Grant, Scope};
use lgwks_larry::contracts::command::{Command, CommandContent, CommandKind};
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::contracts::error::AuthorityError;
use lgwks_larry::contracts::event::{Event, EventKind};
use lgwks_larry::contracts::ids::{CommandId, OperationId, RunId, TenantId, WorkerId};
use lgwks_larry::contracts::replay::{CapabilitySnapshot, PolicySnapshot, ValiditySnapshot};
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::{Journal, JournalEntry};
use lgwks_larry::runtime::payload::WorkProposal;
use lgwks_larry::runtime::projection::FoldProjection;
use lgwks_larry::runtime::protocol::{PrincipalIssuer, ProtocolCapability, ProtocolOffer};
use lgwks_larry::runtime::{Runtime, RuntimeSettings, TickReport, restore};
use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::json::Value;

/// Every journey runs each of these seeds.
const SEEDS: u64 = 64;
/// The two tenants every journey runs.
const TENANTS: [u8; 2] = [1, 2];

/// The public runtime over the atomic owner.
type TestRuntime = Runtime<FoldProjection, AtomicOwner>;
/// Fallible journeys avoid panic-based fixtures.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;
/// One change made to the recorded intent of a journal.
#[derive(Debug, Clone, Copy)]
enum Edit {
    /// Nobody changed the record.
    Unchanged,
    /// The record names another tenant's worker as the presenter.
    AnotherPresenter,
    /// The recorded grant counts tokens while the effect cost requests.
    TokenGrant,
    /// The record holds no grant, as a journal written before this check does.
    NoGrant,
    /// The record spells a reserved UUID at one of its identities (larry#480).
    Reserved(&'static [&'static str], &'static str),
}

/// The two reserved spellings and the reason each refusal names (RFC 9562
/// sections 5.9 and 5.10).
const RESERVED: [(&str, &str); 2] = [
    ("00000000-0000-0000-0000-000000000000", "the nil UUID"),
    ("ffffffff-ffff-ffff-ffff-ffffffffffff", "the max UUID"),
];
/// Every place the recorded presentation names an identity.
const DOORS: [&[&str]; 3] = [&["holder"], &["grant", "holder"], &["grant", "tenant"]];

/// Seeded instant inside every platform's time range.
fn instant(seed: u64) -> Outcome<SystemTime> {
    Ok(SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(seed.saturating_add(100)))
        .ok_or("fixture instant overflow")?)
}

/// The virtual clock at `instant(seed)`.
fn clock_at(seed: u64) -> Outcome<Clock> {
    Ok(Clock::virtual_at(
        instant(seed)?.duration_since(SystemTime::UNIX_EPOCH)?,
    ))
}

/// The end of every grant and of the runtime's validity window.
fn expiry(seed: u64) -> Outcome<SystemTime> {
    instant(seed.saturating_add(1_000))
}

/// Settings under policy revision 1, which allows `allowed`.
fn settings(seed: u64, allowed: &[Scope]) -> Outcome<RuntimeSettings> {
    Ok(RuntimeSettings::with_defaults(
        PolicySnapshot::new(1, allowed.iter().copied().collect()),
        CapabilitySnapshot::new([Scope::FileRead].into_iter().collect()),
        ValiditySnapshot::new(expiry(seed)?),
        BudgetUnit::Requests,
        1_000,
    ))
}

/// A new runtime that allows file reads.
fn fresh(seed: u64, owner: AtomicOwner) -> Outcome<TestRuntime> {
    Ok(Runtime::new(
        settings(seed, &[Scope::FileRead])?,
        owner,
        clock_at(seed)?,
    )?)
}

/// The worker that holds `tenant`'s grant.
fn worker(tenant: u8) -> WorkerId {
    admitted(WorkerId::from_bytes, [tenant.saturating_add(40); 16])
}

/// A grant of file reads in `unit`, held by the tenant's own worker.
fn grant(tenant: u8, unit: BudgetUnit, seed: u64) -> Outcome<Grant> {
    Ok(Grant::new(
        admitted(TenantId::from_bytes, [tenant; 16]),
        worker(tenant),
        BTreeSet::from([Scope::FileRead]),
        Budget::new(3, unit),
        expiry(seed)?,
        0,
    )?)
}

/// One retry-safe submission of `tenant`, costing three requests.
fn command(tenant: u8, seed: u64) -> Outcome<Command> {
    let mut bytes = [tenant; 16];
    for (slot, value) in bytes.iter_mut().zip(seed.to_be_bytes()) {
        *slot = value;
    }
    let tenant = admitted(TenantId::from_bytes, [tenant; 16]);
    let proposal = WorkProposal::new(
        admitted(RunId::from_bytes, bytes),
        tenant,
        admitted(OperationId::from_bytes, bytes),
        BTreeSet::from([Scope::FileRead]),
        3,
        BudgetUnit::Requests,
        ReconciliationStrategy::IdempotentRetrySafe,
    );
    Ok(Command::new(
        admitted(CommandId::from_bytes, bytes),
        tenant,
        Vec::new(),
        CommandContent::new(
            CommandKind::Submit,
            lgwks_std::json::to_vec(&proposal)?.into_boxed_slice(),
        ),
    )?)
}

/// The tenants in an order the seed picks.
fn order(seed: u64) -> [u8; 2] {
    let [first, second] = TENANTS;
    if seed & 1 == 0 {
        [first, second]
    } else {
        [second, first]
    }
}

/// The other tenant.
fn other(tenant: u8) -> u8 {
    let [first, second] = TENANTS;
    if tenant == first { second } else { first }
}

/// The offer of a headless client `issuer` authenticated as `principal`.
fn offer(
    issuer: &PrincipalIssuer,
    runtime: &TestRuntime,
    tenant: u8,
    principal: WorkerId,
) -> ProtocolOffer {
    let tenant = admitted(TenantId::from_bytes, [tenant; 16]);
    ProtocolOffer::new(
        tenant,
        runtime.settings().protocol_range(),
        BTreeSet::from([ProtocolCapability::SubmitCommand]),
        true,
        false,
    )
    .authenticated(issuer.authenticate(tenant, principal))
}

/// The journal of one displayed effect of `tenant` whose reply was lost, so a
/// restart may send it again.
fn lost_reply(tenant: u8, seed: u64) -> Outcome<Journal> {
    let mut owner = AtomicOwner::new(seed, 0);
    owner.lose_reply = true;
    let mut runtime = fresh(seed, owner)?;
    let command = command(tenant, seed)?;
    let shown = runtime.display(
        &command,
        worker(tenant),
        &[grant(tenant, BudgetUnit::Requests, seed)?],
    )?;
    let issuer = runtime.principal_issuer()?;
    let own = offer(&issuer, &runtime, tenant, worker(tenant));
    runtime.submit_protocol(&own, command, Some(shown))?;
    runtime.tick()?;
    assert_eq!(
        runtime.owner().executed().len(),
        1,
        "seed {seed}: the effect was sent once"
    );
    Ok(runtime.into_journal())
}

/// Applies `edit` to one recorded intent, writing JSON the runtime itself encodes.
fn apply(edit: Edit, record: &mut Value, tenant: u8) -> Outcome {
    let (path, value): (&[&str], Vec<u8>) = match edit {
        Edit::Unchanged => return Ok(()),
        Edit::NoGrant => {
            if let Some(fields) = record.as_object_mut() {
                fields.remove("presentation");
            }
            return Ok(());
        }
        Edit::AnotherPresenter => (
            &["holder"],
            lgwks_std::json::to_vec(&worker(other(tenant)))?,
        ),
        Edit::TokenGrant => (
            &["grant", "budget", "unit"],
            lgwks_std::json::to_vec(&BudgetUnit::Tokens)?,
        ),
        Edit::Reserved(door, text) => (door, format!("\"{text}\"").into_bytes()),
    };
    let mut slot = record.get_mut("presentation");
    for name in path {
        slot = slot.and_then(|held| held.get_mut(*name));
    }
    if let Some(held) = slot {
        *held = lgwks_std::json::from_slice(&value)?;
    }
    Ok(())
}

/// The same history with `edit` applied to every recorded intent: the record a
/// tampered or older journal would hold.
fn rewrite(journal: &Journal, tenant: u8, edit: Edit) -> Outcome<Journal> {
    let mut rebuilt = Journal::new(journal.capacity())?;
    for entry in journal.entries() {
        match *entry {
            JournalEntry::Command(ref command) => {
                rebuilt.accept_command(command.clone())?;
            }
            JournalEntry::Event(ref event) => {
                let payload = if event.kind() == EventKind::EffectIntentRecorded {
                    let mut record: Value = lgwks_std::json::from_slice(event.payload())?;
                    apply(edit, &mut record, tenant)?;
                    lgwks_std::json::to_vec(&record)?
                } else {
                    event.payload().to_vec()
                };
                rebuilt.record(Event::new(
                    event.tenant(),
                    event.run(),
                    event.sequence(),
                    event.causal_parents().to_vec(),
                    event.kind(),
                    payload.into_boxed_slice(),
                )?)?;
            }
            _ => return Err("an entry kind this rewrite does not know".into()),
        }
    }
    Ok(rebuilt)
}

/// Restores `journal` under `allowed`, reaches the authority source and ticks
/// once: what the owner executed, and what the tick reported.
fn retry(journal: Journal, seed: u64, allowed: &[Scope]) -> Outcome<(usize, TickReport)> {
    let mut restored: TestRuntime = restore(
        settings(seed, allowed)?,
        AtomicOwner::new(seed, 0),
        clock_at(seed)?,
        journal,
    )?;
    let epoch = restored.fence().epoch()?;
    restored.fence_mut().authenticate(epoch)?;
    let report = restored.tick()?;
    Ok((restored.owner().executed().len(), report))
}

/// The refusals the effect boundary named in `report`, rendered.
fn authority_refusals(report: &TickReport) -> Vec<String> {
    report
        .refused()
        .iter()
        .filter(|entry| matches!(entry.1, RuntimeError::Authority(_)))
        .map(|entry| entry.1.to_string())
        .collect()
}

/// Asserts the restored retry of `journal` never reaches the owner and the
/// boundary names `named`.
fn assert_not_resent(journal: Journal, seed: u64, allowed: &[Scope], named: &str) -> Outcome {
    let (sent, report) = retry(journal, seed, allowed)?;
    assert_eq!(sent, 0, "seed {seed}: the owner is not reached");
    let refusals = authority_refusals(&report);
    assert!(
        refusals.iter().any(|line| line.contains(named)),
        "seed {seed}: {named} is refused: {refusals:?}"
    );
    Ok(())
}

/// Every seed and tenant: the unedited record is sent again exactly once, and
/// the retry of the edited one is refused at the boundary naming `named`.
fn refused_before_the_retry(edit: Edit, named: &str) -> Outcome {
    for seed in 0..SEEDS {
        for tenant in order(seed) {
            let journal = lost_reply(tenant, seed)?;
            let (sent, report) = retry(
                rewrite(&journal, tenant, Edit::Unchanged)?,
                seed,
                &[Scope::FileRead],
            )?;
            assert_eq!(
                (sent, authority_refusals(&report).len()),
                (1, 0),
                "seed {seed} tenant {tenant}: the recorded grant still covers its retry"
            );
            assert_not_resent(
                rewrite(&journal, tenant, edit)?,
                seed,
                &[Scope::FileRead],
                named,
            )?;
        }
    }
    Ok(())
}

// A worker authenticated as itself submits the display another worker holds.
// Nothing is journaled and the owner is never reached; the holder's own
// submission of the same display still dispatches once. The same holder rule
// stands at the reach, for a record that names another presenter.
#[test]
fn a_foreign_holder_is_refused_at_the_boundary() -> Outcome {
    for seed in 0..SEEDS {
        let mut runtime = fresh(seed, AtomicOwner::new(seed, 0))?;
        let issuer = runtime.principal_issuer()?;
        for tenant in order(seed) {
            let command = command(tenant, seed)?;
            let shown = runtime.display(
                &command,
                worker(tenant),
                &[grant(tenant, BudgetUnit::Requests, seed)?],
            )?;
            let before = (runtime.journal().len(), runtime.owner().executed().len());
            let foreign = offer(&issuer, &runtime, tenant, worker(other(tenant)));
            let refused = runtime.submit_protocol(&foreign, command.clone(), Some(shown.clone()));
            assert!(
                matches!(
                    refused,
                    Err(RuntimeError::Authority(AuthorityError::ForeignHolder {
                        holder,
                        presenter,
                    })) if holder == worker(tenant) && presenter == worker(other(tenant))
                ),
                "seed {seed} tenant {tenant}: a foreign holder is refused: {refused:?}"
            );
            runtime.tick()?;
            assert_eq!(
                (runtime.journal().len(), runtime.owner().executed().len()),
                before,
                "seed {seed} tenant {tenant}: nothing was recorded or sent"
            );
            let own = offer(&issuer, &runtime, tenant, worker(tenant));
            runtime.submit_protocol(&own, command, Some(shown))?;
            runtime.tick()?;
            assert_eq!(
                runtime.owner().executed().len(),
                before.1.saturating_add(1),
                "seed {seed} tenant {tenant}: the holder's own display dispatches"
            );
        }
    }
    refused_before_the_retry(Edit::AnotherPresenter, "holder")
}

// A grant in another unit covers nothing at display, and a recorded grant whose
// unit is not the cost's is refused before the retry reaches the owner.
#[test]
fn a_unit_mismatch_is_refused() -> Outcome {
    for seed in 0..SEEDS {
        let mut runtime = fresh(seed, AtomicOwner::new(seed, 0))?;
        for tenant in order(seed) {
            let tokens = runtime.display(
                &command(tenant, seed)?,
                worker(tenant),
                &[grant(tenant, BudgetUnit::Tokens, seed)?],
            );
            assert!(
                matches!(tokens, Err(RuntimeError::Binding(_))),
                "seed {seed} tenant {tenant}: a token grant covers no request cost: {tokens:?}"
            );
        }
    }
    refused_before_the_retry(Edit::TokenGrant, "unit mismatch")
}

// A restart under a policy that no longer allows the scope, at the same
// revision, must not send the effect again on the strength of the old decision.
#[test]
fn sim_a_restored_effect_is_judged_by_the_current_policy() -> Outcome {
    for seed in 0..SEEDS {
        for tenant in order(seed) {
            assert_not_resent(
                lost_reply(tenant, seed)?,
                seed,
                &[],
                "outside the current resource policy",
            )?;
        }
    }
    Ok(())
}

/// The bytes of the one recorded intent in `journal`.
fn intent_bytes(journal: &Journal) -> Outcome<usize> {
    journal
        .entries()
        .iter()
        .find_map(|entry| {
            if let JournalEntry::Event(ref event) = *entry
                && event.kind() == EventKind::EffectIntentRecorded
            {
                Some(event.payload().len())
            } else {
                None
            }
        })
        .ok_or_else(|| "no intent is recorded".into())
}

// A refusal at the boundary writes nothing, so a restart under a policy that
// allows the scope again sends the effect once. The recorded grant's cost in
// journal bytes is printed and bounded.
#[test]
fn sim_a_refused_retry_leaves_the_record_for_a_later_restart() -> Outcome {
    for seed in 0..SEEDS {
        for tenant in order(seed) {
            let journal = lost_reply(tenant, seed)?;
            let recorded = journal.len();
            let mut narrowed: TestRuntime = restore(
                settings(seed, &[])?,
                AtomicOwner::new(seed, 0),
                clock_at(seed)?,
                journal,
            )?;
            let epoch = narrowed.fence().epoch()?;
            narrowed.fence_mut().authenticate(epoch)?;
            narrowed.tick()?;
            let kept = narrowed.into_journal();
            assert_eq!(
                kept.len(),
                recorded,
                "seed {seed} tenant {tenant}: the refusal invents no outcome"
            );
            let (sent, report) = retry(kept, seed, &[Scope::FileRead])?;
            assert_eq!(
                (sent, authority_refusals(&report).len()),
                (1, 0),
                "seed {seed} tenant {tenant}: the allowed restart sends it once"
            );
        }
    }
    let journal = lost_reply(1, 0)?;
    let with = intent_bytes(&journal)?;
    let without = intent_bytes(&rewrite(&journal, 1, Edit::NoGrant)?)?;
    writeln!(
        std::io::stdout().lock(),
        "intent record: {without} bytes without the grant, {with} with it"
    )?;
    assert!(
        (1..512).contains(&with.saturating_sub(without)),
        "the recorded grant costs under 512 bytes: {without} then {with}"
    );
    Ok(())
}

// larry#480 at this recorded door: a journal that names the nil or max UUID as a
// holder or tenant of its grant (CWE-639) restores nothing, and the refusal names
// the reserved value. The unedited journal of the same seed is sent once.
#[test]
fn sim_a_recorded_reserved_holder_is_refused_at_restore() -> Outcome {
    for seed in 0..SEEDS {
        for tenant in order(seed) {
            let journal = lost_reply(tenant, seed)?;
            for door in DOORS {
                for (text, said) in RESERVED {
                    let restored: Result<TestRuntime, _> = restore(
                        settings(seed, &[Scope::FileRead])?,
                        AtomicOwner::new(seed, 0),
                        clock_at(seed)?,
                        rewrite(&journal, tenant, Edit::Reserved(door, text))?,
                    );
                    let refusal = restored.err().map(|cause| format!("{cause:?}"));
                    assert!(
                        refusal.as_deref().is_some_and(|line| line.contains(said)),
                        "seed {seed} tenant {tenant} {door:?}: {said} is refused: {refusal:?}"
                    );
                }
            }
            let (sent, _) = retry(journal, seed, &[Scope::FileRead])?;
            assert_eq!(
                sent, 1,
                "seed {seed} tenant {tenant}: the kept record is sent"
            );
        }
    }
    Ok(())
}

// A bound effect whose record holds no grant has no holder or unit to judge, so
// it is not sent again.
#[test]
fn sim_a_bound_effect_with_no_recorded_grant_is_not_sent_again() -> Outcome {
    refused_before_the_retry(Edit::NoGrant, "no recorded grant")
}
