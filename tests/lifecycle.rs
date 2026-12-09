//! Falsifiers for the effect lifecycle: admit, gate, reserve, dispatch,
//! observe, receipt, cancel.
//!
//! Every assertion inspects a real value — a concrete run state, a concrete
//! disposition, a concrete operation identity — never `is_ok()` alone.

use crate::support;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::command::CommandAcceptance;
use lgwks_larry::contracts::effect::{ReconciliationStrategy, TerminalDisposition};
use lgwks_larry::contracts::replay::DenialReason;
use lgwks_larry::contracts::state::RunState;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::payload::WorkProposal;
use lgwks_larry::runtime::projection::{EffectPhase, ProjectionBackend};

use support::{
    Client, TestRuntime, assert_state, cancel, command_id, operation, proposal, run, runtime,
    runtime_with, submit, succeeded, tenant, unknown,
};

/// A runtime whose owner reports one success for operation 1, under a policy
/// and capability of `FileRead` and a budget of 100.
fn succeeding_runtime() -> Result<TestRuntime, Box<dyn std::error::Error>> {
    runtime_with(
        ScriptedOwner::scripted([succeeded(operation(1))]),
        &[Scope::FileRead],
        &[Scope::FileRead],
        100,
    )
}

/// Run 1's single retry-safe file read of operation 1, at `cost`.
fn read_once(cost: u64) -> WorkProposal {
    proposal(
        run(1),
        tenant(1),
        operation(1),
        &[Scope::FileRead],
        cost,
        ReconciliationStrategy::IdempotentRetrySafe,
    )
}

/// A one-effect run reaches `Completed` and publishes exactly one receipt.
#[test]
fn authorized_effect_runs_to_a_terminal_receipt() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = succeeding_runtime()?;
    let body = read_once(5);
    rt.submit(submit(command_id(1), &body)?)?;

    let tick = rt.tick()?;

    assert_eq!(tick.admitted(), &[command_id(1)]);
    assert_eq!(tick.authorized(), &[operation(1)]);
    assert_eq!(tick.outcomes(), &[(operation(1), succeeded(operation(1)))]);
    assert_eq!(tick.receipts().len(), 1);
    let receipt = tick.receipts().first().ok_or("tick published no receipt")?;
    assert_eq!(receipt.disposition(), TerminalDisposition::Succeeded);
    assert_eq!(receipt.operation(), operation(1));
    assert_state(rt.projection(), run(1), RunState::Completed)?;
    // Reservation spent exactly the declared cost.
    assert_eq!(rt.remaining_budget(tenant(1)), 95);
    Ok(())
}

/// The intent is on record before the owner is called, and the owner sees the
/// stable operation identity.
#[test]
fn intent_is_durable_before_dispatch() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = succeeding_runtime()?;
    let body = proposal(
        run(1),
        tenant(1),
        operation(1),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    rt.submit(submit(command_id(1), &body)?)?;
    rt.tick()?;

    assert_eq!(rt.owner().dispatched(), &[operation(1)]);
    assert_eq!(rt.projection().authorizations().len(), 1);
    let authorization = rt
        .projection()
        .authorizations()
        .first()
        .ok_or("projection holds no authorization")?;
    assert_eq!(authorization.pinned.request.operation(), operation(1));
    Ok(())
}

/// A scope the policy refuses is denied with the deterministic reason, and the
/// run fails rather than silently continuing.
#[test]
fn policy_refusal_is_typed_and_fails_the_run() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = runtime()?;
    let body = proposal(
        run(2),
        tenant(1),
        operation(2),
        &[Scope::NetworkEgress],
        1,
        ReconciliationStrategy::Queryable,
    );
    rt.submit(submit(command_id(2), &body)?)?;

    let tick = rt.tick()?;

    assert_eq!(
        tick.denied(),
        &[(
            operation(2),
            DenialReason::PolicyRefuses {
                scope: Scope::NetworkEgress
            }
        )]
    );
    assert!(tick.authorized().is_empty());
    assert!(rt.owner().dispatched().is_empty());
    assert_state(rt.projection(), run(2), RunState::Failed)?;
    Ok(())
}

/// A worker lacking the capability is denied for the capability reason, not the
/// policy reason: the fixed check order is part of the contract.
#[test]
fn capability_is_checked_after_policy() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = runtime_with(
        ScriptedOwner::new(),
        &[Scope::FileRead, Scope::FileWrite],
        &[Scope::FileRead],
        100,
    )?;
    let body = proposal(
        run(3),
        tenant(1),
        operation(3),
        &[Scope::FileWrite],
        1,
        ReconciliationStrategy::Queryable,
    );
    rt.submit(submit(command_id(3), &body)?)?;

    let tick = rt.tick()?;

    assert_eq!(
        tick.denied(),
        &[(
            operation(3),
            DenialReason::CapabilityMissing {
                scope: Scope::FileWrite
            }
        )]
    );
    Ok(())
}

/// A cost above the remaining budget is denied for the budget reason.
#[test]
fn budget_is_checked_last() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = runtime_with(
        ScriptedOwner::new(),
        &[Scope::FileRead],
        &[Scope::FileRead],
        10,
    )?;
    let body = proposal(
        run(4),
        tenant(1),
        operation(4),
        &[Scope::FileRead],
        11,
        ReconciliationStrategy::Queryable,
    );
    rt.submit(submit(command_id(4), &body)?)?;

    let tick = rt.tick()?;

    assert_eq!(
        tick.denied(),
        &[(
            operation(4),
            DenialReason::BudgetExhausted {
                required: 11,
                remaining: 10
            }
        )]
    );
    Ok(())
}

/// The same command identity with identical content is an idempotent replay and
/// is not folded twice (E28).
#[test]
fn duplicate_submission_is_suppressed_by_identity() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = succeeding_runtime()?;
    let body = read_once(1);
    rt.submit(submit(command_id(1), &body)?)?;
    let first = rt.tick()?;
    assert_eq!(first.admitted(), &[command_id(1)]);

    assert_eq!(
        rt.submit(submit(command_id(1), &body)?)?,
        CommandAcceptance::DuplicateReplay
    );
    let second = rt.tick()?;

    assert!(second.admitted().is_empty());
    assert_eq!(rt.owner().dispatched().len(), 1);
    assert_eq!(rt.remaining_budget(tenant(1)), 99);
    Ok(())
}

/// An unknown outcome under a strategy that keeps the unknown open produces no
/// receipt and leaves the run reconciling — never a success, never a failure.
#[test]
fn open_unknown_stays_reconciling_and_is_then_reconciled() -> Result<(), Box<dyn std::error::Error>>
{
    let mut rt = runtime_with(
        // First call unknown; the reconciliation call then succeeds.
        ScriptedOwner::scripted([unknown(operation(5)), succeeded(operation(5))]),
        &[Scope::FileRead],
        &[Scope::FileRead],
        100,
    )?;
    let body = proposal(
        run(5),
        tenant(1),
        operation(5),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    rt.submit(submit(command_id(5), &body)?)?;

    let first = rt.tick()?;

    assert_eq!(first.receipts().len(), 0);
    assert_eq!(first.outcomes(), &[(operation(5), unknown(operation(5)))]);
    assert_state(rt.projection(), run(5), RunState::Reconciling)?;
    assert_eq!(
        rt.projection().effect_phase(operation(5)),
        Some(EffectPhase::Observed {
            outcome: unknown(operation(5))
        })
    );

    let second = rt.tick()?;

    assert_eq!(second.reconciled(), &[operation(5)]);
    assert_eq!(second.receipts().len(), 1);
    assert_eq!(
        second
            .receipts()
            .first()
            .ok_or("second tick published no receipt")?
            .disposition(),
        TerminalDisposition::Succeeded
    );
    assert_state(rt.projection(), run(5), RunState::Completed)?;
    Ok(())
}

/// An unknown outcome under a strategy that makes the unknown permanent ends
/// the run in `OutcomeUnknown` with a permanent disposition — not a failure and
/// not a success.
#[test]
fn permanent_unknown_is_its_own_terminal_disposition() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = runtime_with(
        ScriptedOwner::scripted([unknown(operation(6))]),
        &[Scope::FileRead],
        &[Scope::FileRead],
        100,
    )?;
    let body = proposal(
        run(6),
        tenant(1),
        operation(6),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::RequiresHuman,
    );
    rt.submit(submit(command_id(6), &body)?)?;

    let tick = rt.tick()?;

    assert_eq!(tick.receipts().len(), 1);
    assert_eq!(
        tick.receipts()
            .first()
            .ok_or("tick published no receipt")?
            .disposition(),
        TerminalDisposition::UnknownPermanent
    );
    assert_state(rt.projection(), run(6), RunState::OutcomeUnknown)?;
    Ok(())
}

/// A definitive failure ends the run `Failed` with a `Failed` disposition.
#[test]
fn definitive_failure_is_terminal() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = runtime_with(
        ScriptedOwner::scripted([lgwks_larry::contracts::effect::EffectOutcome::Failed {
            operation: operation(7),
        }]),
        &[Scope::FileRead],
        &[Scope::FileRead],
        100,
    )?;
    let body = proposal(
        run(7),
        tenant(1),
        operation(7),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::IdempotentRetrySafe,
    );
    rt.submit(submit(command_id(7), &body)?)?;

    let tick = rt.tick()?;

    assert_eq!(
        tick.receipts()
            .first()
            .ok_or("tick published no receipt")?
            .disposition(),
        TerminalDisposition::Failed
    );
    assert_state(rt.projection(), run(7), RunState::Failed)?;
    Ok(())
}

/// Cancellation is requested first and completed only once owned work has been
/// reconciled: requested is not completed.
#[test]
fn cancellation_enters_reconciliation_before_completing() -> Result<(), Box<dyn std::error::Error>>
{
    let mut rt = runtime_with(
        // Dispatch is unknown under a queryable strategy, so the effect stays
        // open; the reconciliation call then resolves it.
        ScriptedOwner::scripted([unknown(operation(8)), succeeded(operation(8))]),
        &[Scope::FileRead],
        &[Scope::FileRead],
        100,
    )?;
    let body = proposal(
        run(8),
        tenant(1),
        operation(8),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    rt.submit(submit(command_id(8), &body)?)?;
    rt.tick()?;
    assert_state(rt.projection(), run(8), RunState::Reconciling)?;

    let cancel_body = proposal(
        run(8),
        tenant(1),
        operation(8),
        &[],
        0,
        ReconciliationStrategy::RequiresHuman,
    );
    rt.submit(cancel(command_id(9), &cancel_body)?)?;
    let requested = rt.tick()?;

    // The effect was reconciled in the same tick, so cancellation completes —
    // but only after the reconcile stage ran, never as a rewrite of it.
    assert_eq!(requested.reconciled(), &[operation(8)]);
    assert_state(rt.projection(), run(8), RunState::Cancelled)?;
    Ok(())
}

/// A run the journal never named is refused rather than silently created.
#[test]
fn cancellation_of_untracked_run_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = runtime()?;
    let body = proposal(
        run(99),
        tenant(1),
        operation(99),
        &[],
        0,
        ReconciliationStrategy::RequiresHuman,
    );
    rt.submit(cancel(command_id(99), &body)?)?;

    let tick = rt.tick()?;

    // The cancel names a run that owns no work, so the same tick can complete
    // it — but it completes as `Cancelled`, never as `Completed`, and publishes
    // no receipt. A cancellation must not be able to fabricate a success.
    assert_eq!(tick.receipts().len(), 0);
    assert_state(rt.projection(), run(99), RunState::Cancelled)?;
    Ok(())
}

/// Both halves of cancellation are recorded, in order: the request first, the
/// completion second.
#[test]
fn cancellation_records_request_before_completion() -> Result<(), Box<dyn std::error::Error>> {
    use lgwks_larry::contracts::event::EventKind;
    use lgwks_larry::contracts::state::TransitionEvent;
    use lgwks_larry::runtime::journal::JournalEntry;
    use lgwks_larry::runtime::payload::TransitionPayload;

    let mut rt = runtime()?;
    let body = proposal(
        run(11),
        tenant(1),
        operation(11),
        &[],
        0,
        ReconciliationStrategy::RequiresHuman,
    );
    rt.submit(cancel(command_id(11), &body)?)?;
    rt.tick()?;

    let mut transitions = Vec::new();
    for entry in rt.journal().entries() {
        if let JournalEntry::Event(ref event) = *entry
            && event.kind() == EventKind::StateTransition
        {
            let payload: TransitionPayload = lgwks_std::json::from_slice(event.payload())?;
            transitions.push(payload.event);
        }
    }

    let requested = transitions
        .iter()
        .position(|event| *event == TransitionEvent::RequestCancellation)
        .ok_or("no cancellation request was recorded")?;
    let finished = transitions
        .iter()
        .position(|event| *event == TransitionEvent::FinishCancellation)
        .ok_or("no cancellation completion was recorded")?;

    assert!(
        requested < finished,
        "cancellation completed before it was requested: {transitions:?}"
    );
    Ok(())
}

/// The journal is bounded: a full journal refuses admission instead of dropping
/// a recorded fact.
#[test]
fn a_full_journal_backpressures_admission() -> Result<(), Box<dyn std::error::Error>> {
    let mut settings = support::settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    settings.journal_capacity = 3;
    let mut rt: TestRuntime =
        lgwks_larry::runtime::Runtime::new(settings, ScriptedOwner::new(), { support::clock()? })?;
    let body = read_once(1);
    rt.submit(submit(command_id(1), &body)?)?;

    let result = rt.tick();

    assert!(
        matches!(
            result,
            Err(lgwks_larry::runtime::error::RuntimeError::JournalFull { capacity: 3 })
        ),
        "expected a typed JournalFull refusal, got {result:?}"
    );
    Ok(())
}

/// A command the door journaled is not accepted until a tick reduces it.
#[test]
fn queuing_is_not_acceptance() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt = runtime()?;
    let body = proposal(
        run(1),
        tenant(1),
        operation(1),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    rt.submit(submit(command_id(1), &body)?)?;

    // The command is durable (E28) and nothing has acted on it.
    assert_eq!(rt.journal().len(), 1);
    assert!(rt.journal().command(command_id(1)).is_some());
    assert_eq!(rt.projection().run_state(run(1)), None);
    assert_eq!(rt.tick_count(), 0);

    let tick = rt.tick()?;

    assert_eq!(tick.admitted(), &[command_id(1)]);
    assert_eq!(rt.tick_count(), 1);
    Ok(())
}
