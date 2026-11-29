//! Sealed runs leave the runtime (larry#489, ADR 0186).
//!
//! A tick that starts with a full run table, or a journal near a ceiling,
//! retires every run that can never do anything again: a terminal run, or one
//! still in `Draft` that no question tracks, with no command pending and every
//! reserved effect reconciled. Its entries leave the journal, its view leaves
//! the projection, and the journal keeps its tombstone. Open work is never
//! retired, so a table full of open runs still refuses the next one.

use std::collections::{BTreeMap, BTreeSet};

use larry_contracts::command::CommandKind;
use larry_contracts::event::EventKind;
use larry_contracts::ids::RunId;
use larry_contracts::state::RunState;

use super::{Runtime, approval};
use crate::error::RuntimeError;
use crate::journal::JournalEntry;
use crate::journal::retired::Tombstone;
use crate::owner::EffectOwner;
use crate::payload::CommandAcceptedPayload;
use crate::projection::{EffectPhase, ProjectionBackend};

impl<P, O> Runtime<P, O>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    /// Retires what can leave, when the run table or the journal needs room.
    ///
    /// # Errors
    ///
    /// The journal's refusal to sync or compact, and the fold's refusal of the
    /// retained history.
    pub(super) fn retire_if_due(&mut self) -> Result<(), RuntimeError> {
        let capacity = self.settings.run_capacity;
        // Every tracked run has a view, so the views alone say when the table
        // can be full.
        if self.projection.run_count() < capacity && !self.journal.near_ceiling() {
            return Ok(());
        }
        let leaving = self.retirable()?;
        let gone: BTreeSet<RunId> = leaving.keys().copied().collect();
        let keep = self.settings.tenant_share(capacity);
        self.journal.retire(leaving.into_iter().collect(), keep)?;
        if gone.is_empty() {
            return Ok(());
        }
        self.projection.rebuild(&self.journal)?;
        self.live.retain(|_, live| !gone.contains(&live.intent.run));
        for run in &gone {
            if let Some(held) = self.runs.remove(run)
                && let Some(count) = self.run_counts.get_mut(&held.tenant)
            {
                *count = count.saturating_sub(1);
            }
        }
        self.questions = approval::Book::rebuild(&self.journal);
        Ok(())
    }

    /// The tombstone of every run that can leave.
    fn retirable(&self) -> Result<BTreeMap<RunId, Tombstone>, RuntimeError> {
        let pending = self.pending_runs();
        let mut leaving = BTreeMap::new();
        for run in self.projection.run_ids() {
            let state = self.projection.run_state(run);
            let finished = state.is_some_and(RunState::is_terminal);
            if (finished || state == Some(RunState::Draft)) && !pending.contains(&run) {
                let tenant = self.tenant_of(run)?;
                let kept = Tombstone {
                    tenant,
                    commands: Vec::new(),
                    operations: Vec::new(),
                    spent: 0,
                };
                leaving.insert(run, kept);
            }
        }
        let reservations = self
            .projection
            .intents()
            .iter()
            .zip(self.projection.authorizations());
        for (intent, authorization) in reservations {
            let reconciled = matches!(
                self.projection.effect_phase(intent.operation),
                Some(EffectPhase::Reconciled { .. })
            );
            if !reconciled {
                leaving.remove(&intent.run);
            } else if let Some(kept) = leaving.get_mut(&intent.run) {
                kept.operations.push(intent.operation);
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
