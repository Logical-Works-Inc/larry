//! How a journal retires runs, and what it keeps of them (larry#489).
//!
//! A retired run's commands and events are gone, so [`Retired`] is what still
//! answers for it and refuses a replay: its tenant and the state it ended in,
//! its command identities and its operations. It also holds what each tenant's
//! retired runs spent, so a fold gives no budget back, and how many of each
//! tenant's facts left, so a consumer cursor never skips one.

use std::collections::{BTreeMap, BTreeSet};

use larry_contracts::ids::{CommandId, OperationId, RunId, TenantId};
use larry_contracts::state::RunState;

use super::{Journal, JournalEntry};
use crate::consumer::{ConsumerIndex, entry_tenant};

impl Journal {
    /// Drops the entries of every run in `leaving`, keeps their tombstones and
    /// counts the facts that left.
    pub(crate) fn retire(&mut self, leaving: Vec<(RunId, Tombstone)>) {
        let runs: BTreeSet<RunId> = leaving.iter().map(|&(run, _)| run).collect();
        let commands: BTreeSet<CommandId> = leaving
            .iter()
            .flat_map(|retiring| retiring.1.commands.iter().copied())
            .collect();
        let history = std::mem::take(&mut self.entries);
        let numbers = std::mem::take(&mut self.sequences);
        for (entry, sequence) in history.into_iter().zip(numbers) {
            let gone = match entry {
                JournalEntry::Command(ref command) => commands.contains(&command.id()),
                JournalEntry::Event(ref event) => runs.contains(&event.run()),
            };
            if gone {
                self.retired.shed(entry_tenant(&entry));
            } else {
                self.entries.push(entry);
                self.sequences.push(sequence);
            }
        }
        for run in &runs {
            self.last_sequence.remove(run);
        }
        self.command_index = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match *entry {
                JournalEntry::Command(ref command) => Some((command.id(), index)),
                JournalEntry::Event(_) => None,
            })
            .collect();
        // A recorded principal leaves with its answer, so the map stays bounded
        // by the entries (larry#486).
        self.principals
            .retain(|id, _| self.command_index.contains_key(id));
        // Rebuilt by the next read: a retirement pays for no hash.
        self.consumer_index = ConsumerIndex::default();
        for (run, kept) in leaving {
            self.retired.insert(run, kept);
        }
    }

    /// What still refuses the runs whose entries left.
    pub(crate) const fn retired(&self) -> &Retired {
        &self.retired
    }

    /// Whether this journal has never recorded anything.
    pub(crate) fn is_fresh(&self) -> bool {
        self.entries.is_empty() && self.retired.is_empty()
    }
}

/// What a retired run still answers: whose it was and the state it ended in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sealed {
    /// The tenant the run belonged to.
    pub(crate) tenant: TenantId,
    /// The state the run ended in.
    pub(crate) state: RunState,
}

/// One run as it retires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tombstone {
    /// What the run still answers.
    pub(crate) sealed: Sealed,
    /// The commands the run accepted.
    pub(crate) commands: Vec<CommandId>,
    /// The operations the run reserved.
    pub(crate) operations: Vec<OperationId>,
    /// What the run's reservations spent from its tenant's budget.
    pub(crate) spent: u64,
}

/// The retired runs a journal still answers for.
#[derive(Debug, Clone, Default)]
pub(crate) struct Retired {
    /// What each retired run still answers.
    runs: BTreeMap<RunId, Sealed>,
    /// The retired run each command identity belonged to.
    commands: BTreeMap<CommandId, RunId>,
    /// The operations of the retired runs.
    operations: BTreeSet<OperationId>,
    /// What each tenant's retired runs spent from its budget.
    spent: BTreeMap<TenantId, u64>,
    /// How many facts left each tenant's history. A consumer's cursor chain
    /// starts from this count, so a cursor taken before a retirement of its
    /// tenant's facts is stale and one taken after it stays valid.
    shed: BTreeMap<TenantId, usize>,
}

impl Retired {
    /// Whether no run was ever retired here.
    fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Holds `tombstone` for `run` and adds its spend.
    fn insert(&mut self, run: RunId, tombstone: Tombstone) {
        let spent = self.spent.entry(tombstone.sealed.tenant).or_insert(0);
        *spent = spent.saturating_add(tombstone.spent);
        for command in tombstone.commands {
            self.commands.insert(command, run);
        }
        self.operations.extend(tombstone.operations);
        self.runs.insert(run, tombstone.sealed);
    }

    /// Notes that one more of `tenant`'s facts left the history.
    fn shed(&mut self, tenant: TenantId) {
        let total = self.shed.entry(tenant).or_insert(0);
        *total = total.saturating_add(1);
    }

    /// How many facts left each tenant's history.
    pub(crate) const fn shed_counts(&self) -> &BTreeMap<TenantId, usize> {
        &self.shed
    }

    /// What each retired run still answers, for the projection to hold.
    pub(crate) const fn runs(&self) -> &BTreeMap<RunId, Sealed> {
        &self.runs
    }

    /// The tenant of a retired run.
    pub(crate) fn owner(&self, run: RunId) -> Option<TenantId> {
        self.runs.get(&run).map(|sealed| sealed.tenant)
    }

    /// The retired run that accepted `command`, and its tenant.
    pub(crate) fn command(&self, command: CommandId) -> Option<(RunId, TenantId)> {
        let run = *self.commands.get(&command)?;
        Some((run, self.owner(run)?))
    }

    /// Whether a retired run reserved `operation`.
    pub(crate) fn reserved(&self, operation: OperationId) -> bool {
        self.operations.contains(&operation)
    }

    /// What each tenant's retired runs spent.
    pub(crate) const fn spent(&self) -> &BTreeMap<TenantId, u64> {
        &self.spent
    }
}

#[cfg(test)]
mod tests {
    use larry_contracts::command::{Command, CommandContent, CommandKind};
    use larry_contracts::event::{Event, EventKind, EventSequence};
    use larry_contracts::ids::{CommandId, RunId, TenantId, WorkerId};
    use larry_contracts::state::RunState;

    use super::super::Journal;
    use super::{Sealed, Tombstone};

    /// Fallible test outcome.
    type Outcome = Result<(), Box<dyn std::error::Error>>;

    /// larry#489: a journal whose every run retired is not a first start, so a
    /// restore never hands it a fresh offline allowance.
    #[test]
    fn sim_a_journal_of_retired_runs_only_is_not_fresh() -> Outcome {
        for seed in 1_u8..5 {
            let tenant = TenantId::from_bytes([seed; 16])?;
            let run = RunId::from_bytes([seed.saturating_add(10); 16])?;
            let mut journal = Journal::new(8)?;
            assert!(journal.is_fresh(), "seed {seed}: nothing recorded yet");
            journal.record(Event::new(
                tenant,
                run,
                EventSequence::FIRST,
                Vec::new(),
                EventKind::CommandAccepted,
                vec![seed].into_boxed_slice(),
            )?)?;
            assert!(!journal.is_fresh(), "seed {seed}: one fact");
            let state = RunState::Completed;
            let kept = Tombstone {
                sealed: Sealed { tenant, state },
                commands: Vec::new(),
                operations: Vec::new(),
                spent: u64::from(seed),
            };
            journal.retire(vec![(run, kept)]);
            assert!(journal.is_empty(), "seed {seed}: every entry left");
            assert!(!journal.is_fresh(), "seed {seed}");
            assert_eq!(
                journal.retired().spent().get(&tenant),
                Some(&u64::from(seed))
            );
        }
        Ok(())
    }

    /// larry#486: the principal recorded beside a retired answer leaves with it, and
    /// the one beside an answer that stays is kept.
    #[test]
    fn sim_a_retired_answer_drops_its_recorded_principal() -> Outcome {
        for seed in 1_u8..64 {
            let tenant = TenantId::from_bytes([seed; 16])?;
            let who = WorkerId::from_bytes([seed.saturating_add(1); 16])?;
            let mut journal = Journal::new(8)?;
            let mut ids = Vec::new();
            for byte in [seed.saturating_add(2), seed.saturating_add(3)] {
                let id = CommandId::from_bytes([byte; 16])?;
                let body = CommandContent::new(CommandKind::Answer, Box::from([byte]));
                let answer = Command::new(id, tenant, Vec::new(), body)?;
                journal.accept_presented(answer, Some(who))?;
                ids.push(id);
            }
            let &[gone, stays] = ids.as_slice() else {
                return Err("two answers were accepted".into());
            };
            let run = RunId::from_bytes([seed.saturating_add(4); 16])?;
            let state = RunState::Completed;
            let kept = Tombstone {
                sealed: Sealed { tenant, state },
                commands: vec![gone],
                operations: Vec::new(),
                spent: 0,
            };
            journal.retire(vec![(run, kept)]);
            assert_eq!(journal.principal(gone), None, "seed {seed}");
            assert_eq!(journal.principal(stays), Some(who), "seed {seed}");
        }
        Ok(())
    }
}
