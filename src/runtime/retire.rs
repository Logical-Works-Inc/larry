//! Sealed runs leave the runtime (larry#489).
//!
//! A tick that starts with a full run table, or with a journal past four fifths
//! of either ceiling or refused an append for room (larry#764), retires every
//! run that can never do anything again: a terminal run, or one still in `Draft`
//! that no question tracks, with no command pending and every reserved effect
//! reconciled. An admission refused at the journal's reserve does the same. Its
//! entries leave the journal, its view leaves the projection, and the journal
//! keeps what still answers for it and refuses a replay: the projection reports
//! the run's last state and tenant. Open work is never retired, so a table full
//! of open runs still refuses the next one. A journal file is rewritten without
//! the retired history (larry#792).

use std::collections::{BTreeMap, BTreeSet};

use crate::contracts::command::CommandKind;
use crate::contracts::event::EventKind;
use crate::contracts::ids::{RunId, TenantId};
use crate::contracts::state::RunState;

use super::{Runtime, approval};
use crate::runtime::error::RuntimeError;
#[cfg(test)]
#[path = "sim_budget.rs"]
mod sim_budget;
use crate::runtime::journal::JournalEntry;
use crate::runtime::journal::retired::{Sealed, Tombstone};
use crate::runtime::owner::EffectOwner;
use crate::runtime::payload::CommandAcceptedPayload;
use crate::runtime::projection::{EffectPhase, ProjectionBackend};

impl<P, O> Runtime<P, O>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    /// Retires what can leave, when the run table is full or the journal is
    /// pressed for room.
    ///
    /// # Errors
    ///
    /// The fold's refusal of the history, and a journal file's refusal of its
    /// rewrite.
    pub(super) fn retire_if_due(&mut self) -> Result<(), RuntimeError> {
        // Every tracked run has a view, so the views alone say when the table
        // can be full.
        let roomy = self.projection.run_count() < self.settings.run_capacity;
        if roomy && !self.journal.is_pressed() {
            return Ok(());
        }
        let leaving = self.retirable()?;
        if leaving.is_empty() {
            return Ok(());
        }
        let gone: BTreeSet<RunId> = leaving.keys().copied().collect();
        let leaving: Vec<(RunId, Tombstone)> = leaving.into_iter().collect();
        self.journal.retire(&leaving)?;
        self.projection.rebuild(&self.journal)?;
        self.live
            .retain(|_, live| !gone.contains(&live.intent.run()));
        for run in &gone {
            if let Some(held) = self.runs.remove(run) {
                self.release_tracked_run(held.tenant);
            }
        }
        self.questions = approval::Book::rebuild(&self.journal)?;
        Ok(())
    }

    /// Gives back one tracked-run slot and, when it was the tenant's last, its
    /// run count and budget counter.
    ///
    /// A tenant with no counter reads its remainder from
    /// [`Runtime::remaining_budget`], which charges what the journal's retired
    /// store keeps, so dropping the entry bounds the budget map by tenants
    /// with tracked runs without giving budget back (larry#864, larry#489).
    fn release_tracked_run(&mut self, tenant: TenantId) {
        let left = match self.run_counts.get_mut(&tenant) {
            Some(count) => {
                *count = count.saturating_sub(1);
                *count
            }
            None => 0,
        };
        if left == 0 {
            self.run_counts.remove(&tenant);
            self.budgets.remove(&tenant);
        }
    }

    /// The tombstone of every run that can leave.
    fn retirable(&self) -> Result<BTreeMap<RunId, Tombstone>, RuntimeError> {
        let pending = self.pending_runs();
        let mut leaving = BTreeMap::new();
        for run in self.projection.run_ids() {
            let ended = self
                .projection
                .run_state(run)
                .filter(|state| state.is_terminal() || *state == RunState::Draft);
            if let Some(state) = ended
                && !pending.contains(&run)
            {
                let tenant = self.tenant_of(run)?;
                let kept = Tombstone {
                    sealed: Sealed { tenant, state },
                    commands: Vec::new(),
                    operations: Vec::new(),
                    spent: 0,
                };
                leaving.insert(run, kept);
            }
        }
        // A table full of open work costs no walk of the history.
        if leaving.is_empty() {
            return Ok(leaving);
        }
        let reservations = self
            .projection
            .intents()
            .iter()
            .zip(self.projection.authorizations());
        for (intent, authorization) in reservations {
            let reconciled = matches!(
                self.projection.effect_phase(intent.operation()),
                Some(EffectPhase::Reconciled { .. })
            );
            if !reconciled {
                leaving.remove(&intent.run());
            } else if let Some(kept) = leaving.get_mut(&intent.run()) {
                kept.operations.push(intent.operation());
                let cost = authorization.pinned.request.cost();
                kept.spent = kept.spent.saturating_add(cost);
            }
        }
        for entry in self.journal.entries() {
            match *entry {
                // A question tracks a run still in `Draft` for its answer.
                JournalEntry::Command(ref command)
                    if command.content().kind() == CommandKind::Ask =>
                {
                    if let Some(run) = approval::run_of(command) {
                        let run = run?;
                        if self.projection.run_state(run) == Some(RunState::Draft) {
                            leaving.remove(&run);
                        }
                    }
                }
                JournalEntry::Event(ref event) if event.kind() == EventKind::CommandAccepted => {
                    if let Some(kept) = leaving.get_mut(&event.run()) {
                        let payload: CommandAcceptedPayload =
                            lgwks_std::json::from_slice(event.payload())?;
                        kept.commands.push(payload.command);
                    }
                }
                JournalEntry::Command(_) | JournalEntry::Event(_) => {}
            }
        }
        Ok(leaving)
    }
}
