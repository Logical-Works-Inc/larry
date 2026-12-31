//! larry#839: what an admission at a tenant's run share asks of the fold.
//!
//! A tenant at its share frees one sealed terminal run. Finding it read the
//! whole receipt list once for every run row, so one admission cost rows times
//! history (CWE-407). The projection here is the shipped fold, counting how
//! often the list is asked for.

use crate::sim_kit;
use crate::support;

use std::cell::Cell;
use std::collections::BTreeMap;

use lgwks_larry::contracts::authority::{Grant, Scope};
use lgwks_larry::contracts::effect::{EffectIntent, ReconciliationStrategy, TerminalReceipt};
use lgwks_larry::contracts::event::Event;
use lgwks_larry::contracts::ids::{OperationId, RunId, TenantId, WorkerId};
use lgwks_larry::contracts::replay::{EffectRequest, ReplayRecord};
use lgwks_larry::contracts::state::RunState;
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::Journal;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::{EffectPhase, FoldProjection, ProjectionBackend};
use lgwks_larry::runtime::{Runtime, TickItem};

use sim_kit::{Sim, replay};
use support::{
    Client, clock, command_id, operation, proposal, run, settings, submit, succeeded, tenant,
    unknown,
};

/// The shipped fold and the number of times its receipt list was asked for.
#[derive(Default)]
struct Counted {
    fold: FoldProjection,
    lists: Cell<usize>,
}

impl ProjectionBackend for Counted {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            fold: FoldProjection::with_capacity(capacity),
            lists: Cell::new(0),
        }
    }

    fn rebuild(&mut self, journal: &Journal) -> Result<(), RuntimeError> {
        self.fold.rebuild(journal)
    }

    fn admit(&self, event: &Event) -> Result<(), RuntimeError> {
        self.fold.admit(event)
    }

    fn apply(&mut self, event: &Event) -> Result<(), RuntimeError> {
        self.fold.apply(event)
    }

    fn run_state(&self, run: RunId) -> Option<RunState> {
        self.fold.run_state(run)
    }

    fn run_tenant(&self, run: RunId) -> Option<TenantId> {
        self.fold.run_tenant(run)
    }

    fn run_count(&self) -> usize {
        self.fold.run_count()
    }

    fn effect_phase(&self, operation: OperationId) -> Option<EffectPhase> {
        self.fold.effect_phase(operation)
    }

    fn effect_run(&self, operation: OperationId) -> Option<RunId> {
        self.fold.effect_run(operation)
    }

    fn dispatches(&self, operation: OperationId) -> u8 {
        self.fold.dispatches(operation)
    }

    fn effect_count(&self, run: RunId) -> usize {
        self.fold.effect_count(run)
    }

    fn receipts(&self) -> &[TerminalReceipt] {
        self.lists.set(self.lists.get().saturating_add(1));
        self.fold.receipts()
    }

    fn has_receipt(&self, operation: OperationId) -> bool {
        self.fold.has_receipt(operation)
    }

    fn has_run_receipt(&self, run: RunId) -> bool {
        self.fold.has_run_receipt(run)
    }

    fn authorizations(&self) -> &[ReplayRecord] {
        self.fold.authorizations()
    }

    fn reserved_by_tenant(&self) -> BTreeMap<TenantId, u64> {
        self.fold.reserved_by_tenant()
    }

    fn intents(&self) -> &[EffectIntent] {
        self.fold.intents()
    }

    fn presented(&self, operation: OperationId) -> Option<(&Grant, WorkerId, &EffectRequest)> {
        self.fold.presented(operation)
    }

    fn run_ids(&self) -> Vec<RunId> {
        self.fold.run_ids()
    }
}

/// For 64 seeds, a tenant of four holds its share of two runs, each sealed or
/// left open by the seed, and asks for a third. A sealed one is freed and the
/// third runs; with none sealed the third is refused naming the share. Neither
/// answer reads the receipt list.
#[test]
fn sim_an_admission_at_the_share_reads_no_receipt_list() -> Sim<()> {
    replay(0..64, |seed| -> Sim<(bool, usize)> {
        let mut shared = settings(&[Scope::FileRead], &[Scope::FileRead], 100_000)?;
        shared.run_capacity = 8;
        shared.max_tenants = 4;
        let sealed = [seed & 1 == 0, seed & 2 == 0];
        let outcomes = sealed
            .iter()
            .zip(1_u8..)
            .map(|(&done, index)| {
                if done {
                    succeeded(operation(index))
                } else {
                    unknown(operation(index))
                }
            })
            .chain([succeeded(operation(3))]);
        let owner = ScriptedOwner::scripted(outcomes);
        let mut runtime: Runtime<Counted, ScriptedOwner> = Runtime::new(shared, owner, clock()?)?;
        let work = |index: u8| {
            proposal(
                run(index),
                tenant(1),
                operation(index),
                &[Scope::FileRead],
                1,
                ReconciliationStrategy::Queryable,
            )
        };
        // One tick dispatches both in order, so each takes its own scripted
        // outcome. An unknown `Queryable` one stays open and publishes no
        // receipt; `RequiresHuman` would publish a permanent-unknown one.
        for index in 1_u8..=2 {
            runtime.submit(submit(command_id(index), &work(index))?)?;
        }
        runtime.tick()?;

        let before = runtime.projection().lists.get();
        let refused = match runtime.submit(submit(command_id(3), &work(3))?) {
            Err(error) => Some(error.to_string()),
            Ok(_) => runtime
                .tick()?
                .refused()
                .iter()
                .find(|entry| entry.0 == TickItem::Command(command_id(3)))
                .map(|entry| entry.1.to_string()),
        };
        let read = runtime.projection().lists.get().saturating_sub(before);

        let freed = sealed.contains(&true);
        if freed {
            assert_eq!(refused, None, "seed {seed}: a slot frees");
            assert_eq!(
                runtime.projection().run_state(run(3)),
                Some(RunState::Completed),
                "seed {seed}: the third run ran"
            );
        } else {
            let full = RuntimeError::RunLimitReached { capacity: 2 };
            assert_eq!(
                refused,
                Some(full.to_string()),
                "seed {seed}: the share is full"
            );
        }
        assert_eq!(read, 0, "seed {seed}: the receipt list is never read");
        Ok((freed, runtime.journal().len()))
    })
}
