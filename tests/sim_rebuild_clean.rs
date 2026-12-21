//! A projection rebuilt from a journal is that journal's view and nothing else (D04, E55).
//!
//! The only door to recovery is `ProjectionBackend::rebuild`. An agent that rebuilds into a view
//! that already holds another tenant's runs, rebuilds twice, rebuilds from an empty journal or
//! rebuilds after a corrupt one failed must get exactly what a fresh view gets. Sources: D04
//! (the journal is authoritative), E55 (replay is bit-identical), larry#182 (a restart never
//! recharges a dispatch budget) and larry#208 (spend is per tenant).

use crate::sim_kit;
use crate::support;

use lgwks_larry::contracts::effect::{MAX_EFFECT_ATTEMPTS, ReconciliationStrategy};
use lgwks_larry::contracts::event::{Event, EventKind, EventSequence};
use lgwks_larry::contracts::ids::ContentDigest;
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::Journal;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::{FoldProjection, ProjectionBackend};

use sim_kit::{Offer, Sim, reader, replay, trace, work};
use support::{TestRuntime, operation, run, succeeded, tenant};

/// Everything a view says about the operations and runs the drive touched, as text.
fn view(projection: &FoldProjection) -> Vec<String> {
    let mut lines = vec![
        format!("runs {:?}", projection.run_ids()),
        format!("receipts {:?}", projection.receipts()),
        format!("authorizations {:?}", projection.authorizations()),
        format!("intents {:?}", projection.intents()),
        format!("reserved {:?}", projection.reserved_by_tenant()),
    ];
    for number in 1..=12_u8 {
        lines.push(format!(
            "run {number}: {:?} {:?} {} {}",
            projection.run_state(run(number)),
            projection.run_tenant(run(number)),
            projection.effect_count(run(number)),
            projection.has_run_receipt(run(number)),
        ));
        lines.push(format!(
            "op {number}: {:?} {:?} {} {}",
            projection.effect_phase(operation(number)),
            projection.effect_run(operation(number)),
            projection.dispatches(operation(number)),
            projection.has_receipt(operation(number)),
        ));
    }
    lines
}

/// A runtime that ran `runs` (run, tenant, operation) through to a receipt.
fn ran(runs: &[(u8, u8, u8)]) -> Sim<TestRuntime> {
    let outcomes: Vec<_> = runs
        .iter()
        .map(|&(_, _, op)| succeeded(operation(op)))
        .collect();
    let mut runtime = reader(ScriptedOwner::scripted(outcomes), 100)?;
    for &(number, scope, op) in runs {
        let body = work(
            number,
            scope,
            op,
            2,
            ReconciliationStrategy::IdempotentRetrySafe,
        );
        runtime.offer(number, &body)?;
    }
    runtime.tick()?;
    Ok(runtime)
}

/// A journal whose first record is a transition payload no codec reads.
fn corrupt() -> Sim<Journal> {
    let mut journal = Journal::new(64)?;
    journal.record(Event::new(
        tenant(1),
        run(1),
        EventSequence::new(0),
        Vec::new(),
        EventKind::StateTransition,
        b"not json".to_vec().into_boxed_slice(),
    )?)?;
    Ok(journal)
}

/// A fool rebuilds a view that already holds another tenant's runs, rebuilds twice, rebuilds from
/// a journal with nothing in it and rebuilds after a corrupt journal failed half way: every
/// time the view is exactly the fresh view of the last good journal, the journal itself is
/// never touched, and an operation the journal never saw stays fully spent, not recharged.
#[test]
fn sim_a_rebuild_into_a_used_view_is_the_fresh_view_of_that_journal_alone() -> Sim<()> {
    replay(0_u64..16, |seed| -> Sim<ContentDigest> {
        let first = ran(&[(1, 1, 1), (2, 1, 2), (3, 3, 3)])?;
        let second = ran(&[(5, 2, 5), (6, 2, 6)])?;
        let nothing = reader(ScriptedOwner::new(), 10)?;
        let before = (trace(first.journal()), trace(second.journal()));

        let mut fresh = FoldProjection::default();
        fresh.rebuild(second.journal())?;
        let wanted = view(&fresh);
        assert_eq!(
            fresh.run_count(),
            2,
            "seed {seed}: the second journal has two runs"
        );

        // Used by another journal, then rebuilt.
        let mut used = FoldProjection::default();
        used.rebuild(first.journal())?;
        assert_eq!(
            used.run_count(),
            3,
            "seed {seed}: the first journal has three runs"
        );
        used.rebuild(second.journal())?;
        assert_eq!(
            view(&used),
            wanted,
            "seed {seed}: nothing of the first journal is left"
        );
        assert_eq!(
            used.run_state(run(1)),
            None,
            "seed {seed}: a stranger's run is gone"
        );
        assert_eq!(
            used.effect_run(operation(1)),
            None,
            "seed {seed}: and its operation"
        );
        assert_eq!(
            used.dispatches(operation(1)),
            MAX_EFFECT_ATTEMPTS,
            "seed {seed}: an operation this journal never saw is fully spent, never recharged"
        );

        // Rebuilt twice from the same journal.
        used.rebuild(second.journal())?;
        assert_eq!(
            view(&used),
            wanted,
            "seed {seed}: a second rebuild changes nothing"
        );

        // A corrupt journal fails by name; the next good rebuild owes it nothing.
        let broken = corrupt()?;
        assert!(
            matches!(used.rebuild(&broken), Err(RuntimeError::Codec(_))),
            "seed {seed}: a transition payload no codec reads is a codec refusal"
        );
        used.rebuild(first.journal())?;
        let mut again = FoldProjection::default();
        again.rebuild(first.journal())?;
        assert_eq!(
            view(&used),
            view(&again),
            "seed {seed}: a failed rebuild leaves nothing behind for the next one"
        );

        // A journal with nothing in it folds to nothing, whatever the view held.
        used.rebuild(nothing.journal())?;
        assert_eq!(used.run_count(), 0, "seed {seed}: no runs");
        assert_eq!(
            view(&used),
            view(&FoldProjection::default()),
            "seed {seed}: nothing at all"
        );

        let after = (trace(first.journal()), trace(second.journal()));
        assert_eq!(
            before, after,
            "seed {seed}: rebuilding never writes the journal"
        );
        Ok(trace(second.journal()))
    })
}
