//! How a journal retires runs, and what it keeps of them (larry#489, ADR 0186).
//!
//! A retired run's commands and events are gone, so [`Retired`] is what still
//! refuses them: its tenant, its command identities and its operations. At most
//! `keep` runs per tenant are held. A run older than that is forgotten behind
//! its tenant's watermark, the highest run identity forgotten, so a forgotten
//! run is refused and never run again. Run identities are time ordered
//! (`UUIDv7`), so a new run is past the watermark.

use std::collections::{BTreeMap, BTreeSet};

use larry_contracts::ids::{CommandId, OperationId, RunId, TenantId};
use lgwks_std::json::serde::{Deserialize, Serialize};

use super::{Journal, JournalEntry, durable, held_bytes};
use crate::consumer::{ConsumerIndex, entry_tenant};
use crate::error::RuntimeError;

/// Whether `used` is within a quarter of `limit`.
const fn near(used: usize, limit: usize) -> bool {
    used >= limit.saturating_sub(limit.wrapping_shr(2))
}

impl Journal {
    /// Drops the entries of every run in `leaving`, keeps their tombstones and
    /// counts the facts that left.
    pub(super) fn take_retired(&mut self, leaving: &mut Vec<(RunId, Tombstone)>) {
        if leaving.is_empty() {
            return;
        }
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
                self.retired.shed(entry_tenant(&entry), 1);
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
        // Rebuilt by the next read: a retirement pays for no hash.
        self.consumer_index = ConsumerIndex::default();
        self.bytes = self
            .entries
            .iter()
            .map(held_bytes)
            .fold(0, usize::saturating_add);
        for (run, kept) in leaving.drain(..) {
            self.retired.insert(run, kept);
        }
    }

    /// Retires `leaving`, holds at most `keep` retired runs per tenant, and
    /// compacts a durable file that is mostly retired history.
    ///
    /// # Errors
    ///
    /// The refusal of [`Journal::sync`], and the store's refusal to compact.
    /// Either one latches the journal.
    pub(crate) fn retire(
        &mut self,
        mut leaving: Vec<(RunId, Tombstone)>,
        keep: usize,
    ) -> Result<(), RuntimeError> {
        self.refuse_if_refused()?;
        let outcome = self.retire_file_first(&mut leaving, keep);
        if outcome.is_err() {
            self.refused = true;
        }
        outcome
    }

    /// The steps of [`Journal::retire`].
    fn retire_file_first(
        &mut self,
        leaving: &mut Vec<(RunId, Tombstone)>,
        keep: usize,
    ) -> Result<(), RuntimeError> {
        if let Some(backing) = self.durable.as_mut() {
            for &(run, ref kept) in leaving.iter() {
                backing.stage_retired(run, kept)?;
            }
        }
        self.take_retired(leaving);
        for (tenant, run) in self.retired.keep(keep) {
            if let Some(backing) = self.durable.as_mut() {
                backing.stage_forgotten(tenant, run)?;
            }
        }
        self.sync()?;
        let live = self.entries.len().saturating_add(self.retired.runs().len());
        if let Some(backing) = self.durable.as_mut()
            && backing.due(live)
        {
            let numbered = (self.sequences.as_slice(), self.issued);
            backing.compact(&self.retired, &self.entries, numbered)?;
        }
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

    /// Whether the entries, their bytes or the file are close enough to a
    /// ceiling that sealed history should leave now.
    pub(crate) fn near_ceiling(&self) -> bool {
        near(self.entries.len(), self.capacity)
            || near(self.bytes, self.byte_ceiling)
            || self
                .durable
                .as_ref()
                .is_some_and(durable::Backing::near_ceiling)
    }

    /// The same history under a byte ceiling. A history already past it is
    /// kept whole and takes nothing more until runs retire.
    pub(crate) fn bounded(mut self, byte_ceiling: usize) -> Self {
        self.byte_ceiling = byte_ceiling;
        self
    }

    /// The bytes the retained entries hold.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }
}

/// One retired run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(crate) struct Tombstone {
    /// The tenant the run belonged to.
    pub(crate) tenant: TenantId,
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
    /// Retired runs by identity.
    runs: BTreeMap<RunId, Tombstone>,
    /// The same runs by tenant, oldest identity first.
    held: BTreeMap<TenantId, BTreeSet<RunId>>,
    /// The retired run each command identity belonged to.
    commands: BTreeMap<CommandId, RunId>,
    /// The operations of the held runs.
    operations: BTreeSet<OperationId>,
    /// Each tenant's highest forgotten run.
    forgotten: BTreeMap<TenantId, RunId>,
    /// What each tenant's retired runs spent from its budget.
    spent: BTreeMap<TenantId, u64>,
    /// How many facts left each tenant's history. A consumer's cursor chain
    /// starts from this count, so a cursor taken before a retirement of its
    /// tenant's facts is stale and one taken after it stays valid.
    shed: BTreeMap<TenantId, usize>,
}

impl Retired {
    /// Whether no run was ever retired here.
    pub(crate) fn is_empty(&self) -> bool {
        self.runs.is_empty() && self.forgotten.is_empty()
    }

    /// Holds `tombstone` for `run` and adds its spend.
    pub(crate) fn insert(&mut self, run: RunId, tombstone: Tombstone) {
        self.spend(tombstone.tenant, tombstone.spent);
        self.held.entry(tombstone.tenant).or_default().insert(run);
        for command in &tombstone.commands {
            self.commands.insert(*command, run);
        }
        self.operations.extend(tombstone.operations.iter().copied());
        self.runs.insert(run, tombstone);
    }

    /// Forgets each tenant's oldest runs past `keep` and returns the
    /// watermarks that moved.
    pub(crate) fn keep(&mut self, keep: usize) -> Vec<(TenantId, RunId)> {
        let moved: Vec<(TenantId, RunId)> = self
            .held
            .iter()
            .filter_map(|(tenant, runs)| {
                let excess = runs.len().checked_sub(keep)?;
                let last = runs.iter().take(excess).next_back()?;
                Some((*tenant, *last))
            })
            .collect();
        for &(tenant, run) in &moved {
            self.forget_through(tenant, run);
        }
        moved
    }

    /// Drops every held run of `tenant` up to `run` and raises its watermark
    /// there.
    pub(crate) fn forget_through(&mut self, tenant: TenantId, run: RunId) {
        while let Some(held) = self.held.get_mut(&tenant) {
            let Some(oldest) = held.first().copied().filter(|oldest| *oldest <= run) else {
                break;
            };
            held.remove(&oldest);
            if let Some(tombstone) = self.runs.remove(&oldest) {
                for command in tombstone.commands {
                    self.commands.remove(&command);
                }
                for operation in tombstone.operations {
                    self.operations.remove(&operation);
                }
            }
        }
        let mark = self.forgotten.entry(tenant).or_insert(run);
        *mark = (*mark).max(run);
    }

    /// Notes that `count` more of `tenant`'s facts left the history.
    pub(crate) fn shed(&mut self, tenant: TenantId, count: usize) {
        let total = self.shed.entry(tenant).or_insert(0);
        *total = total.saturating_add(count);
    }

    /// How many facts left each tenant's history.
    pub(crate) const fn shed_counts(&self) -> &BTreeMap<TenantId, usize> {
        &self.shed
    }

    /// Adds `amount` to what `tenant`'s retired runs spent.
    pub(crate) fn spend(&mut self, tenant: TenantId, amount: u64) {
        let spent = self.spent.entry(tenant).or_insert(0);
        *spent = spent.saturating_add(amount);
    }

    /// The tenant of a retired run still held.
    pub(crate) fn owner(&self, run: RunId) -> Option<TenantId> {
        self.runs.get(&run).map(|held| held.tenant)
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

    /// Whether `run` is at or behind `tenant`'s watermark.
    pub(crate) fn behind(&self, tenant: TenantId, run: RunId) -> bool {
        self.forgotten.get(&tenant).is_some_and(|mark| run <= *mark)
    }

    /// What each tenant's retired runs spent.
    pub(crate) const fn spent(&self) -> &BTreeMap<TenantId, u64> {
        &self.spent
    }

    /// The held runs, in identity order.
    pub(crate) const fn runs(&self) -> &BTreeMap<RunId, Tombstone> {
        &self.runs
    }

    /// Each tenant's watermark.
    pub(crate) const fn watermarks(&self) -> &BTreeMap<TenantId, RunId> {
        &self.forgotten
    }
}

#[cfg(test)]
mod tests {
    use larry_contracts::command::{Command, CommandContent, CommandKind};
    use larry_contracts::event::{Event, EventKind, EventSequence};
    use larry_contracts::ids::{CommandId, OperationId, RunId, TenantId};
    use lgwks_bot::kernel::journal::ContinuationPolicy;

    use super::super::Journal;
    use super::super::durable::temp_dir::TempDir;
    use super::Tombstone;
    use crate::error::RuntimeError;

    /// Fallible test outcome.
    type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// The one tenant of the drive.
    fn holder() -> TenantId {
        TenantId::from_bytes([7; 16])
    }

    /// Run `n`'s submit command, with a body `seed` varies.
    fn submitted(seed: u8, n: u8) -> Outcome<Command> {
        let body = CommandContent::new(CommandKind::Submit, vec![n, seed].into_boxed_slice());
        Ok(Command::new(
            CommandId::from_bytes([n; 16]),
            holder(),
            Vec::new(),
            body,
        )?)
    }

    /// Journals run `n`: its command and the event that records it.
    fn journal_run(journal: &mut Journal, seed: u8, n: u8) -> Outcome {
        journal.accept_command(submitted(seed, n)?)?;
        journal.record(Event::new(
            holder(),
            RunId::from_bytes([n; 16]),
            EventSequence::FIRST,
            Vec::new(),
            EventKind::CommandAccepted,
            vec![seed; usize::from(n)].into_boxed_slice(),
        )?)?;
        Ok(())
    }

    /// What a restart must read the same: spend, held runs and refusals.
    fn answers(journal: &mut Journal, seed: u8) -> Outcome {
        let retired = journal.retired();
        assert_eq!(retired.spent().get(&holder()), Some(&50));
        assert_eq!(retired.runs().len(), 10);
        assert_eq!(
            retired.watermarks().get(&holder()),
            Some(&RunId::from_bytes([15; 16]))
        );
        assert!(retired.reserved(OperationId::from_bytes([16; 16])));
        let reused = journal.accept_command(submitted(seed, 16)?);
        assert!(
            matches!(
                reused,
                Err(RuntimeError::RunRetired { run }) if run == RunId::from_bytes([16; 16])
            ),
            "a retired command id is refused: {reused:?}"
        );
        Ok(())
    }

    /// What retiring runs `first..=last` of [`journal_run`] keeps.
    fn tombstones(first: u8, last: u8) -> Vec<(RunId, Tombstone)> {
        (first..=last)
            .map(|n| {
                let kept = Tombstone {
                    tenant: holder(),
                    commands: vec![CommandId::from_bytes([n; 16])],
                    operations: vec![OperationId::from_bytes([n; 16])],
                    spent: 2,
                };
                (RunId::from_bytes([n; 16]), kept)
            })
            .collect()
    }

    /// A journal at `path` holding runs `1..=runs`, synced, and the path of the
    /// successor its first compaction writes.
    fn journalled(
        path: &std::path::Path,
        policy: ContinuationPolicy,
        seed: u8,
        runs: u8,
    ) -> Outcome<(Journal, std::path::PathBuf)> {
        let successor = std::path::PathBuf::from(format!("{}.cont/000001", path.display()));
        let mut journal = Journal::open_with(path, 1_000, policy)?;
        for n in 1..=runs {
            journal_run(&mut journal, seed, n)?;
        }
        journal.sync()?;
        Ok((journal, successor))
    }

    /// One seeded drive of a compaction and of every cut of its successor.
    fn compaction_drive(seed: u8) -> Outcome {
        let guard = TempDir::new()?;
        let path = guard.path().join("compaction.journal");
        let policy = ContinuationPolicy::new(40, 1 << 20)?;
        let (mut journal, successor) = journalled(&path, policy, seed, 30)?;
        assert!(!successor.exists(), "nothing is retired yet");
        journal.retire(tombstones(1, 25), 10)?;
        assert!(successor.exists(), "a mostly dead file continues");
        let entries = journal.entries().to_vec();
        assert_eq!(entries.len(), 10, "five open runs of two entries each");
        let numbers = journal.sequences.clone();
        drop(journal);

        let base = std::fs::read(&path)?;
        let whole = std::fs::read(&successor)?;
        let cuts = (0..whole.len())
            .step_by(usize::from(seed).saturating_add(11))
            .chain([whole.len()]);
        for cut in cuts {
            std::fs::write(&path, &base)?;
            std::fs::write(&successor, whole.get(..cut).ok_or("a prefix")?)?;
            let mut again = Journal::open_with(&path, 1_000, policy)?;
            assert_eq!(again.entries(), entries, "seed {seed} cut {cut}");
            assert_eq!(again.sequences, numbers, "seed {seed} cut {cut}");
            answers(&mut again, seed)?;
            // Whichever generation answered still takes and keeps new work.
            journal_run(&mut again, seed, 31)?;
            again.sync()?;
            drop(again);
            let kept = Journal::open_with(&path, 1_000, policy)?;
            assert_eq!(kept.len(), 12, "seed {seed} cut {cut}: the new run");
        }
        Ok(())
    }

    /// larry#489: a file continues exactly when half of its records are dead,
    /// not one record sooner. Three runs are six records; retiring one leaves
    /// seven records for five live ones, retiring two leaves eight for four.
    #[test]
    fn sim_a_compaction_waits_for_half_the_file_to_be_dead() -> Outcome {
        for (retiring, continues) in [(1_u8, false), (2, true)] {
            let guard = TempDir::new()?;
            let path = guard.path().join("half.journal");
            let policy = ContinuationPolicy::new(4, 1 << 20)?;
            let (mut journal, successor) = journalled(&path, policy, retiring, 3)?;
            journal.retire(tombstones(1, retiring), 10)?;
            assert_eq!(successor.exists(), continues, "{retiring} retired");
        }
        Ok(())
    }

    /// larry#489: a compaction the device refuses latches the journal, as a
    /// refused sync does, so nothing is taken over a file of unknown state.
    #[test]
    fn sim_a_refused_compaction_latches_the_journal() -> Outcome {
        for seed in 0_u8..4 {
            let guard = TempDir::new()?;
            let path = guard.path().join("blocked.journal");
            let policy = ContinuationPolicy::new(4, 1 << 20)?;
            let (mut journal, _) = journalled(&path, policy, seed, 3)?;
            // A file where the successors' directory goes.
            std::fs::write(format!("{}.cont", path.display()), [seed])?;
            let refused = journal.retire(tombstones(1, 2), 10);
            assert!(
                matches!(refused, Err(RuntimeError::Durable(_))),
                "{refused:?}"
            );
            let late = journal.accept_command(submitted(seed, 9)?);
            assert!(matches!(late, Err(RuntimeError::Durable(_))), "{late:?}");
        }
        Ok(())
    }

    /// larry#489: a journal whose every run retired is not a first start,
    /// whether its tombstones are held or only a watermark is left, so a
    /// restore never hands it a fresh offline allowance.
    #[test]
    fn sim_a_journal_of_retired_runs_only_is_not_fresh() -> Outcome {
        for keep in [10_usize, 0] {
            let mut journal = Journal::new(8)?;
            assert!(journal.is_fresh(), "nothing recorded yet");
            journal_run(&mut journal, 1, 1)?;
            journal.retire(tombstones(1, 1), keep)?;
            assert!(journal.is_empty(), "every entry left");
            assert!(!journal.is_fresh(), "keep {keep}");
        }
        Ok(())
    }

    /// larry#489: a mostly retired file continues into a successor holding the
    /// same entries, spend and refusals, and a successor cut at any length
    /// answers the same. Source: log compaction installed only whole (Ongaro
    /// and Ousterhout, "In Search of an Understandable Consensus Algorithm",
    /// 2014, section 7).
    #[test]
    fn sim_a_compacted_journal_reopens_the_same_history() -> Outcome {
        for seed in 0_u8..4 {
            compaction_drive(seed)?;
        }
        Ok(())
    }
}
