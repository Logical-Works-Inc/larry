//! An effect that names no scope is refused, never authorized (larry#476).
//! Source: CWE-862 (missing authorization) and CWE-636 (failing open). The reducer judges
//! coverage scope by scope, so an effect with no scope passed every check. It is refused
//! typed at the door and, from a restored pending set, at the reduce; one tenant's refusal
//! costs another nothing, and a recorded reservation that names no scope does not restore.

use crate::support;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::command::Command;
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::contracts::error::AuthorityError;
use lgwks_larry::contracts::event::{Event, EventKind};
use lgwks_larry::contracts::state::RunState;
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::{Journal, JournalEntry};
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::payload::CommandRefusal;
use lgwks_larry::runtime::projection::ProjectionBackend;
use lgwks_larry::runtime::protocol::{ProtocolCapability, ProtocolOffer};
use lgwks_larry::runtime::{TickItem, restore};
use lgwks_std::json::Value;

use support::{
    Client, TestRuntime, clock, command_id, operation, proposal, run, runtime_with, seeded,
    settings, submit, succeeded, tenant,
};

/// Fallible test outcome; setup failures propagate instead of panicking.
type Outcome = Result<(), Box<dyn std::error::Error>>;

/// The journal ceiling the forged copy is rebuilt under.
const CAPACITY: usize = 1_024;

/// One `Submit` of tenant `n` for run `n`, naming exactly `scopes`.
fn work(n: u8, op: u8, scopes: &[Scope]) -> Result<Command, Box<dyn std::error::Error>> {
    let body = proposal(
        run(n),
        tenant(n),
        operation(op),
        scopes,
        1,
        ReconciliationStrategy::Queryable,
    );
    submit(command_id(n), &body)
}

/// A `FileRead` runtime over `owner`.
fn reader(owner: ScriptedOwner) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    runtime_with(owner, &[Scope::FileRead], &[Scope::FileRead], 100)
}

/// What restoring `journal` into a `FileRead` runtime answers.
fn restored(
    journal: Journal,
) -> Result<Result<TestRuntime, RuntimeError>, Box<dyn std::error::Error>> {
    Ok(restore(
        settings(&[Scope::FileRead], &[Scope::FileRead], 100)?,
        ScriptedOwner::new(),
        clock()?,
        journal,
    ))
}

/// Tenant `n`'s headless offer to submit.
fn offer(n: u8) -> Result<ProtocolOffer, Box<dyn std::error::Error>> {
    let range = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?.protocol_range();
    let offered = [ProtocolCapability::SubmitCommand].into_iter().collect();
    Ok(ProtocolOffer::new(tenant(n), range, offered, true, false))
}

/// The protocol ingress refuses before anything is written, and the other tenant runs.
fn through_the_protocol(seed: u64, op_a: u8, op_b: u8) -> Outcome {
    let mut rt = reader(ScriptedOwner::scripted([succeeded(operation(op_b))]))?;
    let refused = rt.submit_protocol(&offer(1)?, work(1, op_a, &[])?, None);
    assert!(
        matches!(
            refused,
            Err(RuntimeError::Authority(AuthorityError::NoScope))
        ),
        "seed {seed}: refused typed at the ingress: {refused:?}"
    );
    assert_eq!(rt.journal().len(), 0, "seed {seed}: nothing is written");
    rt.submit_protocol(&offer(2)?, work(2, op_b, &[Scope::FileRead])?, None)?;
    rt.tick()?;
    assert_eq!(
        rt.projection().run_state(run(2)),
        Some(RunState::Completed),
        "seed {seed}: the other tenant's effect completes"
    );
    assert_eq!(rt.owner().dispatched(), [operation(op_b)], "seed {seed}");
    assert_eq!(rt.projection().run_state(run(1)), None, "seed {seed}");
    Ok(())
}

/// A restore that holds a scope-less command pending refuses it at the reduce: recorded,
/// never moved, never dispatched, and a restart reads why.
fn through_a_restored_pending_set(seed: u64, op_a: u8, op_b: u8) -> Outcome {
    let bare = work(1, op_a, &[])?;
    let good = work(2, op_b, &[Scope::FileRead])?;
    // Accepted and never reduced: what a writer without the rule could have left pending.
    let mut held = Journal::new(CAPACITY)?;
    for command in if seed % 4 < 2 {
        [bare, good]
    } else {
        [good, bare]
    } {
        held.accept_command(command)?;
    }
    let mut rt: TestRuntime = restore(
        settings(&[Scope::FileRead], &[Scope::FileRead], 100)?,
        ScriptedOwner::scripted([succeeded(operation(op_b))]),
        clock()?,
        held,
    )?;
    // A restored fence reaches nothing until its authority source answers (E71).
    let epoch = rt.fence().epoch()?;
    rt.fence_mut().authenticate(epoch)?;
    let tick = rt.tick()?;
    assert!(
        tick.refused().iter().any(|&(item, ref error)| {
            item == TickItem::Command(command_id(1))
                && matches!(*error, RuntimeError::Authority(AuthorityError::NoScope))
        }),
        "seed {seed}: refused typed at the reduce: {:?}",
        tick.refused()
    );
    assert_eq!(
        rt.projection().run_state(run(2)),
        Some(RunState::Completed),
        "seed {seed}: the other tenant's effect completes"
    );
    assert_eq!(rt.owner().dispatched(), [operation(op_b)], "seed {seed}");
    assert!(
        matches!(
            rt.projection().run_state(run(1)),
            None | Some(RunState::Draft)
        ),
        "seed {seed}: the refused run never moved"
    );
    let journal = rt.into_journal();
    let moved = journal.entries().iter().any(|entry| {
        matches!(*entry, JournalEntry::Event(ref event)
        if event.run() == run(1)
            && matches!(
                event.kind(),
                EventKind::StateTransition | EventKind::EffectIntentRecorded
            ))
    });
    assert!(
        !moved,
        "seed {seed}: the refused run journals no transition and no reservation"
    );
    let again = restored(journal)??;
    assert!(
        again
            .projection()
            .refusals()
            .contains(&(command_id(1), CommandRefusal::NoScope)),
        "seed {seed}: a restart reads why the command never ran"
    );
    Ok(())
}

/// `journal` with every recorded reservation's required scopes emptied: the record a writer
/// without the rule could have left.
fn without_scopes(journal: &Journal) -> Result<Journal, Box<dyn std::error::Error>> {
    let mut forged = Journal::new(CAPACITY)?;
    for entry in journal.entries() {
        match *entry {
            JournalEntry::Command(ref command) => {
                forged.accept_command(command.clone())?;
            }
            JournalEntry::Event(ref event) => {
                let mut payload = event.payload().to_vec();
                if event.kind() == EventKind::EffectIntentRecorded {
                    let mut body: Value = lgwks_std::json::from_slice(&payload)?;
                    let scopes = body
                        .get_mut("authorization")
                        .and_then(|record| record.get_mut("pinned"))
                        .and_then(|pinned| pinned.get_mut("request"))
                        .and_then(|request| request.get_mut("required_scopes"))
                        .ok_or("a reservation records its required scopes")?;
                    *scopes = Value::Array(Vec::new());
                    payload = lgwks_std::json::to_vec(&body)?;
                }
                forged.record(Event::new(
                    event.tenant(),
                    event.run(),
                    event.sequence(),
                    event.causal_parents().to_vec(),
                    event.kind(),
                    payload.into_boxed_slice(),
                )?)?;
            }
            _ => return Err("an unknown journal entry".into()),
        }
    }
    Ok(forged)
}

/// A recorded reservation naming no scope is a record no restore accepts.
fn from_a_forged_record(seed: u64, op: u8) -> Outcome {
    let mut rt = reader(ScriptedOwner::scripted([succeeded(operation(op))]))?;
    rt.submit(work(2, op, &[Scope::FileRead])?)?;
    rt.tick()?;
    let journal = rt.into_journal();
    let forged = without_scopes(&journal)?;
    let answer = restored(forged)?.map(|_restored| ());
    assert!(
        matches!(answer, Err(RuntimeError::Codec(_))),
        "seed {seed}: a reservation with no scope does not restore: {answer:?}"
    );
    restored(journal)??;
    Ok(())
}

#[test]
fn sim_a_scope_less_effect_is_refused_for_two_tenants() -> Outcome {
    for seed in 0_u64..64 {
        let op = u8::try_from(seed % 100)?.saturating_add(3);
        seeded(seed, || {
            through_the_protocol(seed, op, op.saturating_add(100))?;
            through_a_restored_pending_set(seed, op, op.saturating_add(100))?;
            from_a_forged_record(seed, op)
        })?;
    }
    Ok(())
}
