//! How a journal retires runs, and what it keeps of them (larry#489).
//!
//! A retired run's commands and events are gone, so [`Retired`] is what still
//! answers for it and refuses a replay: its tenant and the state it ended in,
//! its command identities and its operations. Those are rows of a database
//! (`store`, larry#786), so memory does not grow with history. It also holds
//! what each tenant's retired runs spent, so a fold gives no budget back, and
//! how many of each tenant's facts left, so a consumer cursor never skips one:
//! both grow with tenants alone. A journal file holds them, and the seal of its
//! database, in the `Kept` records its rewrite starts with (larry#792).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId};
use crate::contracts::state::RunState;
use lgwks_std::json::serde::{Deserialize, Serialize};

mod store;

use self::store::{Answer, COMMAND, OPERATION, RUN, Seal, Store, refused};
use super::{Journal, JournalEntry};
use crate::runtime::consumer::{ConsumerIndex, decoded_size, entry_tenant};
use crate::runtime::error::RuntimeError;

/// The most totals one record of a rewritten file holds, so a record stays well
/// inside the store's frame ceiling.
const PER_RECORD: usize = 256;

/// What a rewritten journal file keeps of the history it dropped, one bounded
/// record at a time (larry#792).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(super) enum Kept {
    /// The batches of the database beside this file that hold the answers.
    Answers(Seal),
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
    /// Writes the answers of every run in `leaving` to the database, then drops
    /// their entries and counts the facts that left. A journal file is then
    /// rewritten to seal the answers and hold what is left (larry#792).
    ///
    /// # Errors
    ///
    /// The refusal of an earlier sync; the database's, which moves nothing; and
    /// the rewrite's, which latches the journal as a refused sync does.
    pub(crate) fn retire(&mut self, leaving: &[(RunId, Tombstone)]) -> Result<(), RuntimeError> {
        self.refuse_if_refused()?;
        let beside = self
            .durable
            .as_ref()
            .map(super::durable::Backing::retired_path);
        self.retired.record(leaving, beside.as_deref())?;
        let runs: BTreeSet<RunId> = leaving.iter().map(|&(run, _)| run).collect();
        let commands: BTreeSet<CommandId> = leaving
            .iter()
            .flat_map(|retiring| retiring.1.commands.iter().copied())
            .collect();
        // One walk folds in place: the journal keeps its own allocation, the
        // command index is rebuilt on the way, and nothing moves twice
        // (larry#415). Where the sequences end the entries end with them, as
        // the paired append leaves them.
        let held = self.entries.len().min(self.sequences.len());
        let mut write = 0_usize;
        let mut bytes = 0_usize;
        self.command_index.clear();
        for read in 0..held {
            let Some(entry) = self.entries.get(read) else {
                break;
            };
            let gone = match *entry {
                JournalEntry::Command(ref command) => commands.contains(&command.id()),
                JournalEntry::Event(ref event) => runs.contains(&event.run()),
            };
            if gone {
                self.retired.shed(entry_tenant(entry));
                continue;
            }
            bytes = bytes.saturating_add(decoded_size(entry));
            if write != read {
                self.entries.swap(write, read);
                self.sequences.swap(write, read);
            }
            if let Some(at_write) = self.entries.get(write) {
                match *at_write {
                    JournalEntry::Command(ref command) => {
                        self.command_index.insert(command.id(), write);
                    }
                    JournalEntry::Event(_) => {}
                }
            }
            write = write.saturating_add(1);
        }
        self.entries.truncate(write);
        self.sequences.truncate(write);
        self.bytes = bytes;
        self.starved = false;
        for run in &runs {
            self.last_sequence.remove(run);
        }
        // A recorded principal leaves with its answer, so the map stays bounded
        // by the entries (larry#486).
        self.principals
            .retain(|id, _| self.command_index.contains_key(id));
        // Rebuilt by the next read: a retirement pays for no hash.
        self.consumer_index = ConsumerIndex::default();
        self.rewrite()
    }

    /// Takes back one record of a rewritten file.
    pub(super) fn take_back(&mut self, kept: Kept) {
        match kept {
            Kept::Issued(sequence) => self.issued = sequence,
            Kept::Answers(seal) => self.retired.claimed = seal,
            Kept::Spent(spent) => self.retired.spent.extend(spent),
            Kept::Shed(shed) => self.retired.shed.extend(shed),
        }
    }

    /// Opens the database beside the file at `path` against what the file's
    /// records sealed.
    ///
    /// # Errors
    ///
    /// As [`Store::reopen`].
    pub(super) fn reopen_retired(&mut self, path: &Path) -> Result<(), RuntimeError> {
        self.retired.rows = Store::reopen(path, self.retired.claimed)?;
        Ok(())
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
    /// The answers on disk; none until a run retires.
    rows: Option<Store>,
    /// What a replayed file's records say the database holds.
    claimed: Seal,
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
        self.seal() == Seal::default()
    }

    /// The batches of the database this journal reads.
    fn seal(&self) -> Seal {
        match self.rows {
            Some(ref rows) => rows.seal(),
            None => Seal::default(),
        }
    }

    /// Writes the answers of `leaving` as one batch and then adds their spend,
    /// into the database beside `file`, or a temporary one for a memory journal.
    /// A refusal moves nothing.
    fn record(
        &mut self,
        leaving: &[(RunId, Tombstone)],
        file: Option<&Path>,
    ) -> Result<(), RuntimeError> {
        let mut answers = Vec::new();
        for &(run, ref kept) in leaving {
            let tenant = *kept.sealed.tenant.as_bytes();
            let run = *run.as_bytes();
            let row = |kind: i64, id: [u8; 16], state: Vec<u8>| Answer {
                kind,
                id,
                tenant,
                run,
                state,
            };
            let state = lgwks_std::json::to_vec(&kept.sealed.state)?;
            answers.push(row(RUN, run, state));
            for command in &kept.commands {
                answers.push(row(COMMAND, *command.as_bytes(), Vec::new()));
            }
            for operation in &kept.operations {
                answers.push(row(OPERATION, *operation.as_bytes(), Vec::new()));
            }
        }
        match self.rows {
            Some(ref mut rows) if rows.is_writer() => rows.record(answers)?,
            Some(_) | None => {
                let mut own = match (self.rows.as_ref(), file) {
                    (Some(shared), _) => shared.fork()?,
                    (None, Some(path)) => Store::at(path)?,
                    (None, None) => Store::temporary()?,
                };
                own.record(answers)?;
                self.rows = Some(own);
            }
        }
        for retiring in leaving {
            let kept = &retiring.1;
            let spent = self.spent.entry(kept.sealed.tenant).or_insert(0);
            *spent = spent.saturating_add(kept.spent);
        }
        Ok(())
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

    /// The row of `kind` found by `id`, if a run that retired here left one.
    fn find(&self, kind: i64, id: [u8; 16]) -> Result<Option<Answer>, RuntimeError> {
        match self.rows.as_ref() {
            Some(rows) => rows.find(kind, id),
            None => Ok(None),
        }
    }

    /// How many times the database's one parsed lookup ran; zero before any
    /// run retired (larry#909).
    #[cfg(test)]
    pub(crate) fn lookups_run(&self) -> Result<i32, RuntimeError> {
        match self.rows.as_ref() {
            Some(rows) => rows.lookups_run(),
            None => Ok(0),
        }
    }

    /// What a retired run still answers.
    pub(crate) fn run(&self, run: RunId) -> Result<Option<Sealed>, RuntimeError> {
        let Some(answer) = self.find(RUN, *run.as_bytes())? else {
            return Ok(None);
        };
        Ok(Some(Sealed {
            tenant: TenantId::from_bytes(answer.tenant).map_err(refused)?,
            state: lgwks_std::json::from_slice(&answer.state)?,
        }))
    }

    /// The tenant of a retired run.
    pub(crate) fn owner(&self, run: RunId) -> Result<Option<TenantId>, RuntimeError> {
        Ok(self.run(run)?.map(|sealed| sealed.tenant))
    }

    /// The retired run that accepted `command`, and its tenant.
    pub(crate) fn command(
        &self,
        command: CommandId,
    ) -> Result<Option<(RunId, TenantId)>, RuntimeError> {
        let Some(answer) = self.find(COMMAND, *command.as_bytes())? else {
            return Ok(None);
        };
        let run = RunId::from_bytes(answer.run).map_err(refused)?;
        let tenant = TenantId::from_bytes(answer.tenant).map_err(refused)?;
        Ok(Some((run, tenant)))
    }

    /// Whether a retired run reserved `operation`.
    pub(crate) fn reserved(&self, operation: OperationId) -> Result<bool, RuntimeError> {
        Ok(self.find(OPERATION, *operation.as_bytes())?.is_some())
    }

    /// What each tenant's retired runs spent.
    pub(crate) const fn spent(&self) -> &BTreeMap<TenantId, u64> {
        &self.spent
    }

    /// What a rewritten file keeps: the database's seal and each tenant's
    /// totals, as records.
    pub(super) fn kept(&self) -> Vec<Kept> {
        let mut kept = vec![Kept::Answers(self.seal())];
        let spent = self.spent.iter().map(|(&tenant, &units)| (tenant, units));
        kept.extend(records(spent, Kept::Spent));
        let shed = self.shed.iter().map(|(&tenant, &facts)| (tenant, facts));
        kept.extend(records(shed, Kept::Shed));
        kept
    }
}

#[cfg(test)]
mod tests {
    use crate::contracts::command::{Command, CommandContent, CommandKind};
    use crate::contracts::event::{Event, EventKind, EventSequence};
    use crate::contracts::ids::{CommandId, RunId, TenantId, WorkerId};
    use crate::contracts::state::RunState;

    use super::super::{Journal, JournalEntry};
    use super::{Sealed, Tombstone};
    use crate::runtime::error::RuntimeError;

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
            entries.retire(&leaving())?;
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
            held.retire(&leaving())?;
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
            journal.retire(&[(run, kept)])?;
            assert!(journal.is_empty(), "seed {seed}: every entry left");
            assert!(!journal.is_fresh(), "seed {seed}");
            assert_eq!(
                journal.retired().spent().get(&tenant),
                Some(&u64::from(seed))
            );
        }
        Ok(())
    }

    /// larry#415: a retirement folds the journal's own allocation back into
    /// itself, so a long-lived runtime pays no reallocation ladder per
    /// retirement: the allocation the entries grew on the way up is the one it
    /// keeps after a retirement that leaves fewer entries than a doubling step
    /// holds.
    #[test]
    fn sim_a_retirement_keeps_the_journals_own_allocation() -> Outcome {
        let tenant = TenantId::from_bytes([7; 16])?;
        let mut journal = Journal::new(256)?;
        // Sixty-five events of sixty-five runs: the entries hold in a
        // 128-slot allocation, one doubling past sixty-four.
        for index in 1_u64..=65 {
            let run = RunId::from_bytes([u8::try_from(index)?.saturating_add(10); 16])?;
            journal.record(Event::new(
                tenant,
                run,
                EventSequence::FIRST,
                Vec::new(),
                EventKind::CommandAccepted,
                vec![7].into_boxed_slice(),
            )?)?;
        }
        let full = journal.entries_capacity();
        // The first run retires: sixty-four entries stay, fewer than one
        // doubling holds.
        let first = RunId::from_bytes([11; 16])?;
        let kept = Tombstone {
            sealed: Sealed {
                tenant,
                state: RunState::Completed,
            },
            commands: Vec::new(),
            operations: Vec::new(),
            spent: 0,
        };
        journal.retire(&[(first, kept)])?;
        assert_eq!(journal.len(), 64, "one event left");
        assert_eq!(journal.last_sequence(first), None, "its sequence left");
        // The fold reuses the allocation: the entries never regrow from
        // scratch, and those that stay keep their order.
        assert!(
            journal.entries_capacity() >= full,
            "the retirement dropped the journal's own allocation: {full} then {}",
            journal.entries_capacity()
        );
        let second = RunId::from_bytes([12; 16])?;
        match *journal.entries().first().ok_or("an event stayed")? {
            JournalEntry::Event(ref event) => assert_eq!(event.run(), second, "order kept"),
            JournalEntry::Command(_) => return Err("a command stayed".into()),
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
            journal.retire(&[(run, kept)])?;
            assert_eq!(journal.principal(gone), None, "seed {seed}");
            assert_eq!(journal.principal(stays), Some(who), "seed {seed}");
        }
        Ok(())
    }
}
