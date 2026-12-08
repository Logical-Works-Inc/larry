//! The bounded, append-only journal: the authoritative record (D04).
//!
//! "Event history is authoritative; graph and context are projections." Every other structure
//! the runtime holds (projection, effect table, ready queue) is derivable from the journal.
//!
//! Two things are recorded, in one order: an accepted [`Command`], once per identity, so
//! duplicate suppression is a fold over the journal; and a recorded [`Event`], gap-free per
//! run and carrying its own payload digest.
//!
//! The journal has a fixed entry ceiling and a byte quota over its retained entries, decoded,
//! and refuses the append that would pass either: backpressure, not a silent drop (Cell 05,
//! larry#764).
//!
//! A journal opened with [`Journal::open`] is durable (larry#75): each entry the index takes is
//! staged, and `Journal::sync` writes every staged entry to its
//! `lgwks_bot::kernel::journal::RecordJournal` file in one write and one sync. The runtime
//! syncs before every owner reach and before every tick returns; the next open replays the
//! file through the same acceptance rules. [`Journal::new`] is memory-only, and so is a clone:
//! the file has one writer. Every record is tagged under the host's [`JournalKey`], so a file
//! rewritten without the key does not open (larry#487).
//!
//! A retired run's entries leave the journal (larry#489); `retired::Retired` keeps what still
//! refuses their replay in a database, not in memory (larry#786). The file is rewritten beside
//! itself and renamed over, so a crash leaves one whole file (larry#792).

use std::collections::BTreeMap;
use std::path::Path;

mod durable;
mod key;
pub(crate) mod retired;

pub use key::JournalKey;

use crate::contracts::command::{Command, CommandAcceptance, accept};
use crate::contracts::error::CommandError;
use crate::contracts::event::{Event, EventSequence, assign_sequence, validate_append};
use crate::contracts::ids::{CommandId, RunId, WorkerId};

use crate::runtime::consumer::{command_size, decoded_size};
use crate::runtime::error::RuntimeError;
use retired::Retired;

/// The part of each ceiling new work leaves free, and where retiring starts.
const WARNED: usize = 5;

/// The part of each ceiling a run that starts leaves free.
const STARTED: usize = 10;

/// `most` less one `part`th of it.
fn all_but(most: usize, part: usize) -> usize {
    most.saturating_sub(most.div_euclid(part))
}

/// One recorded journal entry, in the order it was recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum JournalEntry {
    /// A command identity was accepted for the first time.
    Command(Command),
    /// A fact was recorded.
    Event(Event),
}

/// The authoritative, bounded, append-only record.
///
/// Iteration order is always insertion order; the duplicate index is a
/// [`BTreeMap`], never a `HashMap`, so no operation on the journal depends on
/// hash iteration order. That is a determinism requirement, not a style
/// preference.
#[derive(Debug)]
pub struct Journal {
    /// Recorded facts in append order.
    entries: Vec<JournalEntry>,
    /// Each retained fact's sequence, beside `entries`.
    sequences: Vec<usize>,
    /// The last sequence given out; it never goes back.
    issued: usize,
    /// Accepted command identities mapped to entry offsets.
    command_index: BTreeMap<CommandId, usize>,
    /// The principal the host authenticated for each command that carries one,
    /// bounded by the entries (larry#486).
    principals: BTreeMap<CommandId, WorkerId>,
    /// Last accepted event sequence for each run.
    last_sequence: BTreeMap<RunId, EventSequence>,
    /// Disposable tenant cursor lookup, rebuilt from entries on reopen and
    /// extended on read; appends never hash for it (larry#215, ADR 0121).
    pub(crate) consumer_index: crate::runtime::consumer::ConsumerIndex,
    /// Maximum retained entries.
    capacity: usize,
    /// The retained entries' decoded bytes.
    bytes: usize,
    /// Maximum retained decoded bytes.
    quota: usize,
    /// Set when an append was refused for room; a retirement clears it.
    starved: bool,
    /// Set when a fact arrived that no admission has swept for yet: only a fact
    /// can finish a run.
    unswept: bool,
    /// What still refuses the runs whose entries left.
    retired: Retired,
    /// The file every entry reaches before the index, when opened durable.
    durable: Option<durable::Backing>,
    /// Set by the first refused [`Journal::sync`] (larry#209): the file's
    /// outcome is unknown, so this handle takes no new entry. A restore over
    /// the file is the only way to write again.
    refused: bool,
    /// Whether the next [`Journal::sync`] appends and then refuses as a lost
    /// acknowledgment (larry#182), for the in-crate admission falsifier.
    #[cfg(test)]
    lose_sync: bool,
}

impl Clone for Journal {
    /// The same history, memory-only: the file keeps its one writer, so a
    /// clone never appends to it.
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            sequences: self.sequences.clone(),
            issued: self.issued,
            command_index: self.command_index.clone(),
            principals: self.principals.clone(),
            last_sequence: self.last_sequence.clone(),
            consumer_index: self.consumer_index.clone(),
            capacity: self.capacity,
            bytes: self.bytes,
            quota: self.quota,
            starved: self.starved,
            unswept: self.unswept,
            retired: self.retired.clone(),
            durable: None,
            refused: self.refused,
            #[cfg(test)]
            lose_sync: self.lose_sync,
        }
    }
}

impl Journal {
    /// Opens the durable journal at `path`, bounded to `capacity` entries,
    /// creating the file when it is absent and replaying every entry it holds.
    /// Records are checked against `key` as they replay and tagged under it as
    /// they are appended.
    ///
    /// Each replayed entry passes the same rules a live append does: a command
    /// identity is accepted once, events are gap-free per run, and digests are
    /// re-derived from the parts. A torn tail a killed writer left is taken
    /// back by the store before replay.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Durable`] when the store refuses (another writer holds
    /// the file, committed bytes break the chain, a ceiling, the device),
    /// [`RuntimeError::JournalUnauthenticated`] for a record `key` did not tag
    /// at its position,
    /// [`RuntimeError::Codec`] for a record that does not decode,
    /// [`RuntimeError::DurableRepeat`] for a command recorded twice,
    /// [`RuntimeError::Sequence`] for an event out of order,
    /// [`RuntimeError::JournalFull`] when the file holds more than `capacity`,
    /// and [`RuntimeError::JournalBytesFull`] when it holds more than the
    /// largest byte quota.
    pub fn open(path: &Path, capacity: usize, key: &JournalKey) -> Result<Self, RuntimeError> {
        Self::replayed(path, capacity, key, false)
    }

    /// [`Journal::open`] that also reads a file written before records were
    /// keyed. Records with no version byte are taken on trust, so a host calls
    /// this only for the files it finds before it first uses its key, and
    /// [`Journal::open`] ever after. What is appended is keyed, and the first
    /// keyed record binds everything ahead of it.
    ///
    /// # Errors
    ///
    /// As [`Journal::open`]; a record with no version byte behind a keyed one is
    /// [`RuntimeError::JournalUnauthenticated`].
    pub fn adopt(path: &Path, capacity: usize, key: &JournalKey) -> Result<Self, RuntimeError> {
        Self::replayed(path, capacity, key, true)
    }

    /// The file at `path` replayed through the acceptance rules.
    fn replayed(
        path: &Path,
        capacity: usize,
        key: &JournalKey,
        adopting: bool,
    ) -> Result<Self, RuntimeError> {
        let mut journal = Self::new(capacity)?;
        let (backing, entries) = durable::Backing::open(path, key, adopting)?;
        for (index, held) in entries.into_iter().enumerate() {
            match held {
                durable::Held::Entry(JournalEntry::Command(command), principal) => {
                    if journal.accept_presented(command, principal)? != CommandAcceptance::Initial {
                        return Err(RuntimeError::DurableRepeat { index });
                    }
                }
                durable::Held::Entry(JournalEntry::Event(event), _) => {
                    journal.record(event)?;
                }
                durable::Held::Kept(kept) => journal.take_back(kept),
            }
        }
        journal.reopen_retired(&backing.retired_path())?;
        journal.durable = Some(backing);
        Ok(journal)
    }

    /// Whether this journal is backed by a file.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn is_durable(&self) -> bool {
        self.durable.is_some()
    }

    /// Writes a journal file anew with the seal of the retired answers, each
    /// tenant's totals and the entries left, each at its own sequence. A memory
    /// journal has nothing to write.
    ///
    /// # Errors
    ///
    /// The rewrite's refusal, which latches the journal: the old file is whole
    /// and only a restore over it writes again.
    fn rewrite(&mut self) -> Result<(), RuntimeError> {
        let Some(backing) = self.durable.as_mut() else {
            return Ok(());
        };
        let kept = self.retired.kept();
        let entries = self.entries.iter().zip(&self.sequences);
        let principals = &self.principals;
        let held = entries.map(|(entry, &sequence)| {
            let principal = match *entry {
                JournalEntry::Command(ref command) => principals.get(&command.id()).copied(),
                JournalEntry::Event(_) => None,
            };
            (entry, principal, sequence)
        });
        let written = backing.rewrite(&kept, held, self.issued);
        self.refused = written.is_err();
        written
    }

    /// How many entries the index holds that the file has not synced yet;
    /// always zero for a memory-only journal (test inspection).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn unsynced(&self) -> usize {
        match self.durable.as_ref() {
            Some(backing) => backing.unsynced(),
            None => 0,
        }
    }

    /// Puts every entry taken since the last sync in the file, in one write
    /// and one sync. A memory-only journal, or one with nothing staged, is a
    /// no-op that touches no device.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Durable`] when the store refuses or cannot say whether
    /// the bytes landed, and [`RuntimeError::DurabilityShort`] when its promise
    /// is under a crash. Either one latches the journal: every later
    /// [`Journal::accept_command`] and [`Journal::record`] in this process is
    /// refused with [`RuntimeError::Durable`] before the index moves, and only a
    /// restore over the file writes again (larry#209). A journal built by
    /// [`Journal::lost_acknowledgement`] appends its staged records and then
    /// reports the lost acknowledgment a real store produces (larry#182).
    pub(crate) fn sync(&mut self) -> Result<(), RuntimeError> {
        match self.durable.as_mut() {
            Some(backing) => {
                if let Err(error) = backing.sync() {
                    self.refused = true;
                    return Err(error);
                }
                #[cfg(test)]
                if self.lose_sync {
                    self.lose_sync = false;
                    self.refused = true;
                    return Err(RuntimeError::Durable(
                        lgwks_bot::kernel::journal::JournalError::OutcomeUnknown {
                            cause: std::io::Error::other(
                                "injected: the append's acknowledgment was lost",
                            ),
                        },
                    ));
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// The refusal every write takes once an earlier sync was refused (larry#209).
    ///
    /// The file's outcome is unknown after a refused sync, and the store latches
    /// its own handle for the same reason, so no later append of this process
    /// may move the index or the file. The next open replays the truth.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Durable`] with [`lgwks_bot::kernel::journal::JournalError::OutcomeUnknown`]
    /// while the journal is latched.
    fn refuse_if_refused(&self) -> Result<(), RuntimeError> {
        if self.refused {
            return Err(RuntimeError::Durable(
                lgwks_bot::kernel::journal::JournalError::OutcomeUnknown {
                    cause: std::io::Error::other(
                        "an earlier sync was refused; reopen the journal to replay the file",
                    ),
                },
            ));
        }
        Ok(())
    }

    /// A journal over the same file that reports the next sync as a lost
    /// acknowledgment, after appending what it staged (larry#182).
    ///
    /// The refusal a real store produces when bytes reach the disk and the
    /// confirmation does not reach the caller. Test-only: it exists so the
    /// admission ordering can be falsified against the exact error a store
    /// gives, never a made-up one.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn lost_acknowledgement(mut self) -> Self {
        self.lose_sync = true;
        self
    }

    /// Whether opening took back an append a killed writer never finished
    /// (test inspection).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn torn_tail_repaired(&self) -> bool {
        self.durable
            .as_ref()
            .is_some_and(durable::Backing::torn_tail_repaired)
    }

    /// A journal bounded to `capacity` entries.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::JournalFull`] when `capacity` is zero: a
    /// zero-capacity journal can never record anything, which is a
    /// configuration defect rather than a runtime condition.
    pub fn new(capacity: usize) -> Result<Self, RuntimeError> {
        if capacity == 0 {
            return Err(RuntimeError::JournalFull { capacity });
        }
        Ok(Self {
            entries: Vec::new(),
            sequences: Vec::new(),
            issued: 0,
            consumer_index: crate::runtime::consumer::ConsumerIndex::default(),
            command_index: BTreeMap::new(),
            principals: BTreeMap::new(),
            last_sequence: BTreeMap::new(),
            capacity,
            bytes: 0,
            quota: crate::runtime::MAX_JOURNAL_BYTES,
            starved: false,
            unswept: false,
            retired: Retired::default(),
            durable: None,
            refused: false,
            #[cfg(test)]
            lose_sync: false,
        })
    }

    /// Consumes the journal and returns the same history under a different
    /// entry ceiling.
    ///
    /// Recovery needs this: a journal that filled up is exactly the state a
    /// crash leaves behind, and restoring it into the same ceiling would make
    /// the runtime unable to record the reconciliation it is there to perform.
    /// No entry is copied and no ordering is disturbed.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::JournalFull`] when `capacity` is zero, or when
    /// `capacity` is smaller than the history already recorded — a ceiling
    /// below the current length is a contradiction, not a truncation.
    pub fn reopen(self, capacity: usize) -> Result<Self, RuntimeError> {
        if capacity == 0 || capacity < self.entries.len() {
            return Err(RuntimeError::JournalFull { capacity });
        }
        let consumer_index = crate::runtime::consumer::ConsumerIndex::rebuild(
            &self.entries,
            &self.sequences,
            self.retired.shed_counts(),
        );
        Ok(Self {
            capacity,
            consumer_index,
            ..self
        })
    }

    /// The same history held to `quota` retained bytes, as the runtime that
    /// owns it was configured (larry#764).
    ///
    /// # Errors
    ///
    /// [`RuntimeError::JournalBytesFull`] when the history already holds more.
    pub(crate) fn within(mut self, quota: usize) -> Result<Self, RuntimeError> {
        if self.bytes > quota {
            return Err(RuntimeError::JournalBytesFull {
                limit: quota,
                needed: self.bytes,
            });
        }
        self.quota = quota;
        Ok(self)
    }

    /// Whether finished runs should leave now: the journal, or its file, is past
    /// four fifths of a ceiling, where Cell 05 warns, or refused an append for
    /// room since its last retirement.
    pub(crate) fn is_pressed(&self) -> bool {
        self.starved
            || self.entries.len() >= all_but(self.capacity, WARNED)
            || self.bytes >= all_but(self.quota, WARNED)
            || self.file_room(WARNED).is_err()
    }

    /// Refused when a journal file holds all but one `part`th of its store's
    /// ceilings; a memory journal has none.
    fn file_room(&self, part: usize) -> Result<(), RuntimeError> {
        match self.durable.as_ref() {
            Some(backing) => backing.room(part),
            None => Ok(()),
        }
    }

    /// Takes `command` as new work only while a fifth of each ceiling stays free
    /// for the facts that finish what is already admitted (Cell 05, larry#764).
    ///
    /// # Errors
    ///
    /// [`RuntimeError::JournalFull`] or [`RuntimeError::JournalBytesFull`],
    /// naming the line of the reserve; the journal is then pressed.
    pub(crate) fn admit_room(&mut self, command: &Command) -> Result<(), RuntimeError> {
        let room = self.spare(command_size(command), WARNED);
        self.starved = self.starved || room.is_err();
        room
    }

    /// True once for each batch of facts: a refused admission retires finished
    /// runs only when one could have finished since it last looked, so a caller
    /// retrying against a full journal costs no walk of its history.
    pub(crate) fn take_unswept(&mut self) -> bool {
        std::mem::take(&mut self.unswept)
    }

    /// Whether a run may start: a tenth of each ceiling stays free for its facts
    /// and those of the work already started (larry#764).
    ///
    /// # Errors
    ///
    /// As [`Journal::admit_room`].
    pub(crate) fn start_room(&self) -> Result<(), RuntimeError> {
        self.spare(0, STARTED)
    }

    /// Refused when one more entry of `bytes` bytes would leave less than one
    /// `part`th of either ceiling free.
    fn spare(&self, bytes: usize, part: usize) -> Result<(), RuntimeError> {
        let entries = all_but(self.capacity, part);
        if self.entries.len() >= entries {
            return Err(RuntimeError::JournalFull { capacity: entries });
        }
        let limit = all_but(self.quota, part);
        let needed = self.bytes.saturating_add(bytes);
        if needed > limit {
            return Err(RuntimeError::JournalBytesFull { limit, needed });
        }
        self.file_room(part)
    }

    /// The number of recorded entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing has been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entry ceiling.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// The allocation the entries hold, for the tests that guard a
    /// retirement's reuse of it (larry#415).
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn entries_capacity(&self) -> usize {
        self.entries.capacity()
    }

    /// Whether one more entry would exceed the ceiling.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.entries.len() >= self.capacity
    }

    /// Every recorded entry, in insertion order.
    #[must_use]
    pub fn entries(&self) -> &[JournalEntry] {
        &self.entries
    }

    /// The most recent entry, if any.
    #[must_use]
    pub fn last(&self) -> Option<&JournalEntry> {
        self.entries.last()
    }

    /// The number of distinct runs the journal mentions.
    #[must_use]
    pub fn run_count(&self) -> usize {
        self.last_sequence.len()
    }

    /// The command already accepted under `id`, if any.
    ///
    /// This is the value [`accept`] compares an incoming command against.
    #[must_use]
    pub fn command(&self, id: CommandId) -> Option<&Command> {
        let index = *self.command_index.get(&id)?;
        match *self.entries.get(index)? {
            JournalEntry::Command(ref command) => Some(command),
            JournalEntry::Event(_) => None,
        }
    }

    /// The last recorded sequence for `run`, if it has any events.
    #[must_use]
    pub fn last_sequence(&self, run: RunId) -> Option<EventSequence> {
        self.last_sequence.get(&run).copied()
    }

    /// The next gap-free sequence number for `run`.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Sequence`] when the sequence space is spent.
    pub fn next_sequence(&self, run: RunId) -> Result<EventSequence, RuntimeError> {
        Ok(assign_sequence(self.last_sequence(run))?)
    }

    /// Applies the duplicate-suppression check and records the command if it
    /// is an initial sighting.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Command`] for a same-identity/different-content
    /// retry or a cross-tenant retry, [`RuntimeError::RunRetired`] for the
    /// identity of a retired run's command, [`RuntimeError::JournalFull`] when
    /// the append would exceed the ceiling,
    /// [`RuntimeError::JournalBytesFull`] when it would pass the byte quota,
    /// and the refusal of
    /// `Journal::sync` while an earlier sync is refused (larry#209). A
    /// refused call moves nothing, not even for a retry of a journaled command.
    pub fn accept_command(&mut self, command: Command) -> Result<CommandAcceptance, RuntimeError> {
        self.accept_presented(command, None)
    }

    /// [`Journal::accept_command`], recording beside an initial sighting the
    /// principal the host authenticated for it, which a restore judges an
    /// answer by (larry#486).
    ///
    /// # Errors
    ///
    /// Same conditions as [`Journal::accept_command`].
    pub(crate) fn accept_presented(
        &mut self,
        command: Command,
        principal: Option<WorkerId>,
    ) -> Result<CommandAcceptance, RuntimeError> {
        self.refuse_if_refused()?;
        if let Some((run, expected)) = self.retired.command(command.id())? {
            if expected != command.tenant() {
                return Err(CommandError::TenantMismatch {
                    command: command.id(),
                    expected,
                    got: command.tenant(),
                }
                .into());
            }
            return Err(RuntimeError::RunRetired { run });
        }
        let acceptance = accept(self.command(command.id()), &command)?;
        if acceptance == CommandAcceptance::Initial {
            let id = command.id();
            let index = self.entries.len();
            self.append_indexed(JournalEntry::Command(command), principal)?;
            self.command_index.insert(id, index);
            if let Some(principal) = principal {
                self.principals.insert(id, principal);
            }
        }
        Ok(acceptance)
    }

    /// The principal recorded beside the command accepted under `id`.
    pub(crate) fn principal(&self, id: CommandId) -> Option<WorkerId> {
        self.principals.get(&id).copied()
    }

    /// Records an event after validating gap-free sequencing for its run, and
    /// hands back the event as the journal holds it: that one, and no later
    /// read of the tail, is what a caller folds (larry#862).
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Sequence`] when the candidate would introduce
    /// a gap or reuse a number, [`RuntimeError::JournalFull`] when the append
    /// would exceed the ceiling, [`RuntimeError::JournalBytesFull`] when it
    /// would pass the byte quota, and [`RuntimeError::ForgedRecord`] when the
    /// tail the append left is not the event, so nothing is folded unseen.
    pub fn record(&mut self, event: Event) -> Result<&Event, RuntimeError> {
        self.refuse_if_refused()?;
        let run = event.run();
        validate_append(self.last_sequence(run), event.sequence())?;
        let sequence = event.sequence();
        self.append_indexed(JournalEntry::Event(event), None)?;
        self.unswept = true;
        self.last_sequence.insert(run, sequence);
        let moved = RuntimeError::ForgedRecord {
            run,
            claim: "the journal's tail is not the event it just recorded",
        };
        let Some(tail) = self.entries.last() else {
            return Err(moved);
        };
        match *tail {
            JournalEntry::Event(ref stored) => Ok(stored),
            JournalEntry::Command(_) => Err(moved),
        }
    }

    /// Stages the accepted fact for the file first, when there is one, then
    /// publishes the fact. Tenant descriptors extend on read, never here, so
    /// the hot append path pays no hash per fact (larry#215, ADR 0121).
    ///
    /// # Errors
    ///
    /// The ceiling's refusal, before anything is staged, and
    /// [`RuntimeError::Codec`] when the entry does not encode.
    fn append_indexed(
        &mut self,
        entry: JournalEntry,
        principal: Option<WorkerId>,
    ) -> Result<(), RuntimeError> {
        let held = self.reserve(&entry);
        self.starved = self.starved || held.is_err();
        let held = held?;
        if let Some(backing) = self.durable.as_mut() {
            backing.stage(&entry, principal)?;
        }
        self.bytes = held;
        self.issued = self.issued.saturating_add(1);
        self.sequences.push(self.issued);
        self.entries.push(entry);
        Ok(())
    }

    /// Extends the tenant catch-up index to the journal head. Reads pay for
    /// exactly the facts appended since the last read, once.
    pub(crate) fn sync_consumer_index(&mut self) {
        let shed = self.retired.shed_counts();
        self.consumer_index
            .sync_to(&self.entries, &self.sequences, shed);
    }

    /// The bytes the journal holds once `entry` is in, refused past the entry
    /// bound or the byte quota.
    fn reserve(&self, entry: &JournalEntry) -> Result<usize, RuntimeError> {
        if self.is_full() {
            return Err(RuntimeError::JournalFull {
                capacity: self.capacity,
            });
        }
        let needed = self.bytes.saturating_add(decoded_size(entry));
        if needed > self.quota {
            return Err(RuntimeError::JournalBytesFull {
                limit: self.quota,
                needed,
            });
        }
        Ok(needed)
    }
}
