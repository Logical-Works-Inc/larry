//! How a journal retires runs, and what it keeps of them (larry#489).
//!
//! A retired run's commands and events are gone, so [`Retired`] is what still
//! answers for it and refuses a replay: its tenant and the state it ended in,
//! its command identities and its operations. It also holds what each tenant's
//! retired runs spent, so a fold gives no budget back, and how many of each
//! tenant's facts left, so a consumer cursor never skips one. A journal file
//! holds all of it in the `Kept` records its rewrite starts with (larry#792).

use std::collections::{BTreeMap, BTreeSet};

use larry_contracts::ids::{CommandId, OperationId, RunId, TenantId};
use larry_contracts::state::RunState;
use lgwks_std::json::serde::{Deserialize, Serialize};

use super::{Journal, JournalEntry};
use crate::consumer::{ConsumerIndex, decoded_size, entry_tenant};
use crate::error::RuntimeError;

/// The most answers one record of a rewritten file holds, so a record stays well
/// inside the store's frame ceiling.
const PER_RECORD: usize = 256;

/// What a rewritten journal file keeps of the history it dropped, one bounded
/// record at a time (larry#792).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(super) enum Kept {
    /// Retired runs: whose each was and the state it ended in.
    Runs(Vec<(RunId, TenantId, RunState)>),
    /// The command identities of retired runs.
    Commands(Vec<(CommandId, RunId)>),
    /// The operations of retired runs.
    Operations(Vec<OperationId>),
    /// What each tenant's retired runs spent.
    Spent(Vec<(TenantId, u64)>),
    /// How many facts left each tenant's history.
    Shed(Vec<(TenantId, usize)>),
    /// The last sequence given out before the entry that follows.
    Issued(usize),
}

/// `answers` cut into records of at most [`PER_RECORD`].
fn records<T>(answers: impl Iterator<Item = T>, record: fn(Vec<T>) -> Kept) -> Vec<Kept> {
    let mut answers = answers.peekable();
    let mut cut = Vec::new();
    while answers.peek().is_some() {
        cut.push(record(answers.by_ref().take(PER_RECORD).collect()));
    }
    cut
}

impl Journal {
    /// Drops the entries of every run in `leaving`, keeps their tombstones and
    /// counts the facts that left. A journal file is then rewritten to hold the
    /// answers and what is left (larry#792).
    ///
    /// # Errors
    ///
    /// The refusal of an earlier sync, and the rewrite's, which latches the
    /// journal as a refused sync does.
    pub(crate) fn retire(&mut self, leaving: Vec<(RunId, Tombstone)>) -> Result<(), RuntimeError> {
        self.refuse_if_refused()?;
        let runs: BTreeSet<RunId> = leaving.iter().map(|&(run, _)| run).collect();
        let commands: BTreeSet<CommandId> = leaving
            .iter()
            .flat_map(|retiring| retiring.1.commands.iter().copied())
            .collect();
        let history = std::mem::take(&mut self.entries);
        let numbers = std::mem::take(&mut self.sequences);
        self.bytes = 0;
        self.starved = false;
        for (entry, sequence) in history.into_iter().zip(numbers) {
            let gone = match entry {
                JournalEntry::Command(ref command) => commands.contains(&command.id()),
                JournalEntry::Event(ref event) => runs.contains(&event.run()),
            };
            if gone {
                self.retired.shed(entry_tenant(&entry));
            } else {
                self.bytes = self.bytes.saturating_add(decoded_size(&entry));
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
        self.rewrite()
    }

    /// Takes back one record of a rewritten file.
    pub(super) fn take_back(&mut self, kept: Kept) {
        match kept {
            Kept::Issued(sequence) => self.issued = sequence,
            Kept::Runs(runs) => {
                for (run, tenant, state) in runs {
                    self.retired.runs.insert(run, Sealed { tenant, state });
                }
            }
            Kept::Commands(commands) => self.retired.commands.extend(commands),
            Kept::Operations(operations) => self.retired.operations.extend(operations),
            Kept::Spent(spent) => self.retired.spent.extend(spent),
            Kept::Shed(shed) => self.retired.shed.extend(shed),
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

    /// Every answer, as the records a rewritten file holds it in.
    pub(super) fn kept(&self) -> Vec<Kept> {
        let runs = self
            .runs
            .iter()
            .map(|(&run, sealed)| (run, sealed.tenant, sealed.state));
        let commands = self.commands.iter().map(|(&command, &run)| (command, run));
        let mut kept = records(runs, Kept::Runs);
        kept.extend(records(commands, Kept::Commands));
        kept.extend(records(self.operations.iter().copied(), Kept::Operations));
        let spent = self.spent.iter().map(|(&tenant, &units)| (tenant, units));
        kept.extend(records(spent, Kept::Spent));
        let shed = self.shed.iter().map(|(&tenant, &facts)| (tenant, facts));
        kept.extend(records(shed, Kept::Shed));
        kept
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
    use crate::error::RuntimeError;

    /// Fallible test outcome.
    type Outcome = Result<(), Box<dyn std::error::Error>>;

    /// larry#764: the journal is pressed from four fifths of either ceiling,
    /// and after an append it refused for room, however little it holds. The
    /// retirement that frees the room releases it and its bytes.
    #[test]
    fn sim_a_pressed_journal_is_released_by_the_retirement_that_frees_it() -> Outcome {
        for seed in 1_u8..5 {
            let tenant = TenantId::from_bytes([seed; 16])?;
            let run = RunId::from_bytes([seed.saturating_add(10); 16])?;
            let fact = |at: u64, bytes: usize| -> Result<Event, Box<dyn std::error::Error>> {
                Ok(Event::new(
                    tenant,
                    run,
                    EventSequence::new(at),
                    Vec::new(),
                    EventKind::CommandAccepted,
                    vec![seed; bytes].into_boxed_slice(),
                )?)
            };
            let leaving = || {
                let kept = Tombstone {
                    sealed: Sealed {
                        tenant,
                        state: RunState::Completed,
                    },
                    commands: Vec::new(),
                    operations: Vec::new(),
                    spent: 0,
                };
                vec![(run, kept)]
            };
            let first = EventSequence::FIRST.value();

            let mut entries = Journal::new(10)?;
            for at in 0..7 {
                entries.record(fact(first.saturating_add(at), 1)?)?;
            }
            assert!(!entries.is_pressed(), "seed {seed}: seven of ten");
            entries.record(fact(first.saturating_add(7), 1)?)?;
            assert!(entries.is_pressed(), "seed {seed}: eight of ten");
            entries.retire(leaving())?;
            assert!(!entries.is_pressed(), "seed {seed}: released");

            let mut sized = Journal::new(64)?;
            sized.record(fact(first, 1)?)?;
            let one = sized.bytes;
            let mut held = Journal::new(64)?.within(one.saturating_mul(10))?;
            for at in 0..7 {
                held.record(fact(first.saturating_add(at), 1)?)?;
            }
            assert!(!held.is_pressed(), "seed {seed}: seven tenths");
            let refused = held.record(fact(first.saturating_add(7), one.saturating_mul(4))?);
            assert!(
                matches!(refused, Err(RuntimeError::JournalBytesFull { limit, .. })
                    if limit == one.saturating_mul(10)),
                "seed {seed}: {refused:?}"
            );
            assert_eq!(held.len(), 7, "seed {seed}: nothing written");
            assert!(held.is_pressed(), "seed {seed}: refused for room");
            held.retire(leaving())?;
            assert!(!held.is_pressed(), "seed {seed}: released");
            assert_eq!(held.bytes, 0, "seed {seed}: its bytes left");

            held.record(fact(first, 1)?)?;
            held.record(fact(first.saturating_add(1), 1)?)?;
            let exact = held.bytes;
            let narrowed = held.clone().within(exact.saturating_sub(1));
            assert!(
                matches!(narrowed, Err(RuntimeError::JournalBytesFull { needed, .. })
                    if needed == exact),
                "seed {seed}"
            );
            assert!(
                held.within(exact)?.is_pressed(),
                "seed {seed}: at the quota"
            );
        }
        Ok(())
    }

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
            journal.retire(vec![(run, kept)])?;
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
            journal.retire(vec![(run, kept)])?;
            assert_eq!(journal.principal(gone), None, "seed {seed}");
            assert_eq!(journal.principal(stays), Some(who), "seed {seed}");
        }
        Ok(())
    }
}
