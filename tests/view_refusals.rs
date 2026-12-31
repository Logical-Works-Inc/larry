//! What a refusal of the run view leaves in the journal (larry#79): nothing, when the view
//! judges the fact before it is written.

use std::collections::BTreeMap;

use lgwks_larry::contracts::authority::{Grant, Scope};
use lgwks_larry::contracts::effect::{EffectIntent, ReconciliationStrategy, TerminalReceipt};
use lgwks_larry::contracts::event::{Event, EventKind};
use lgwks_larry::contracts::ids::{OperationId, RunId, TenantId, WorkerId};
use lgwks_larry::contracts::replay::{EffectRequest, ReplayRecord};
use lgwks_larry::contracts::state::RunState;
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::{Journal, JournalEntry};
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::{EffectPhase, FoldProjection, ProjectionBackend};
use lgwks_larry::runtime::{Runtime, TickItem, restore};

use crate::support::{
    Client, TestRuntime, clock, command_id, operation, run, settings, submit, succeeded,
};
use crate::tick_refusals::{refused, work};

/// A projection that refuses run 2's acceptance, standing in for the fold divergence a
/// split between the journal and the projection surfaces: before the fact is written when
/// `AT_THE_DOOR`, else only once the journal holds it.
#[derive(Debug, Default)]
pub(crate) struct Diverging<const AT_THE_DOOR: bool>(FoldProjection);

impl<const AT_THE_DOOR: bool> Diverging<AT_THE_DOOR> {
    /// The refusal of run 2's acceptance, and of no other fact.
    fn judge(event: &Event) -> Result<(), RuntimeError> {
        if event.kind() == EventKind::CommandAccepted && event.run() == run(2) {
            return Err(RuntimeError::FoldDivergence {
                run: event.run(),
                recorded: RunState::Reconciling,
                rederived: RunState::Draft,
            });
        }
        Ok(())
    }
}

impl<const AT_THE_DOOR: bool> ProjectionBackend for Diverging<AT_THE_DOOR> {
    fn with_capacity(capacity: usize) -> Self {
        Self(FoldProjection::new(capacity))
    }

    fn rebuild(&mut self, journal: &Journal) -> Result<(), RuntimeError> {
        self.0.rebuild(journal)
    }

    fn admit(&self, event: &Event) -> Result<(), RuntimeError> {
        if AT_THE_DOOR {
            Self::judge(event)?;
        }
        self.0.admit(event)
    }

    fn apply(&mut self, event: &Event) -> Result<(), RuntimeError> {
        Self::judge(event)?;
        self.0.apply(event)
    }

    fn run_state(&self, run: RunId) -> Option<RunState> {
        self.0.run_state(run)
    }

    fn run_tenant(&self, run: RunId) -> Option<TenantId> {
        self.0.run_tenant(run)
    }

    fn run_count(&self) -> usize {
        self.0.run_count()
    }

    fn effect_phase(&self, operation: OperationId) -> Option<EffectPhase> {
        self.0.effect_phase(operation)
    }

    fn effect_run(&self, operation: OperationId) -> Option<RunId> {
        self.0.effect_run(operation)
    }

    fn dispatches(&self, operation: OperationId) -> u8 {
        self.0.dispatches(operation)
    }

    fn effect_count(&self, run: RunId) -> usize {
        self.0.effect_count(run)
    }

    fn receipts(&self) -> &[TerminalReceipt] {
        self.0.receipts()
    }

    fn has_receipt(&self, operation: OperationId) -> bool {
        self.0.has_receipt(operation)
    }

    fn has_run_receipt(&self, run: RunId) -> bool {
        self.0.has_run_receipt(run)
    }

    fn authorizations(&self) -> &[ReplayRecord] {
        self.0.authorizations()
    }

    fn reserved_by_tenant(&self) -> BTreeMap<TenantId, u64> {
        self.0.reserved_by_tenant()
    }

    fn intents(&self) -> &[EffectIntent] {
        self.0.intents()
    }

    fn presented(&self, operation: OperationId) -> Option<(&Grant, WorkerId, &EffectRequest)> {
        self.0.presented(operation)
    }

    fn run_ids(&self) -> Vec<RunId> {
        self.0.run_ids()
    }
}

/// larry#79: the view judges a fact before the journal takes it, so a fact it refuses is
/// never in the history a restart replays, and the next tenant's command still runs.
#[test]
fn a_fact_the_view_refuses_is_never_written() -> Result<(), Box<dyn std::error::Error>> {
    let mut rt: Runtime<Diverging<true>, ScriptedOwner> = Runtime::new(
        settings(&[Scope::FileRead], &[Scope::FileRead], 100)?,
        ScriptedOwner::scripted([succeeded(operation(3))]),
        clock()?,
    )?;
    for (number, who) in [(2, 1), (3, 2)] {
        rt.submit(submit(
            command_id(number),
            &work(
                number,
                who,
                number,
                1,
                ReconciliationStrategy::IdempotentRetrySafe,
            ),
        )?)?;
    }
    let report = rt.tick()?;
    assert!(
        refused(&report, TickItem::Command(command_id(2)), |refusal| {
            matches!(refusal, RuntimeError::FoldDivergence { .. })
        }),
        "the refusal is typed: {report:?}"
    );
    let written: Vec<RunId> = rt
        .journal()
        .entries()
        .iter()
        .filter_map(|entry| match *entry {
            JournalEntry::Event(ref event) => Some(event.run()),
            JournalEntry::Command(_) | _ => None,
        })
        .collect();
    assert!(
        !written.contains(&run(2)),
        "refused, so not written: {written:?}"
    );
    assert!(
        written.contains(&run(3)),
        "the next tenant's facts are: {written:?}"
    );

    let restored: TestRuntime = restore(
        settings(&[Scope::FileRead], &[Scope::FileRead], 100)?,
        ScriptedOwner::new(),
        clock()?,
        rt.into_journal(),
    )?;
    assert_eq!(
        restored.projection().run_ids(),
        vec![run(3)],
        "a restart replays it"
    );
    Ok(())
}
