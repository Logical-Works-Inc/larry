//! The journal's file (larry#75): every accepted command and recorded event is staged as the
//! in-memory index takes it, and the staged records reach an
//! `lgwks_runtime::kernel::journal::RecordJournal` in one write and one sync (group commit) before
//! the runtime reaches an owner and before a tick returns. A kill -9 loses no fact an owner or
//! a caller saw, and the next open replays every one.
//!
//! Source: lgwks_bot 8.1 `journal::records` (logicalworks-crates#875): compare-and-append, a
//! `ProcessCrash` promise earned per append, a torn tail taken back on open, and committed
//! bytes that do not re-derive the chain refused. A record holds an entry's parts, never its
//! digests: replay rebuilds each entry through `Command::new` and `Event::new`, so a digest in
//! the file is re-derived, never trusted (E55).
//!
//! The store's chain has no key, so a record is a version byte, its parts and a [`JournalKey`]
//! tag over its position, the tag before it and those parts (larry#487). Replay checks the tag
//! before it decodes a byte. A record with no version byte predates the key: it is read only
//! when the host adopts the file, ahead of every versioned record. A tail cut at a record
//! boundary and a deleted file are not detected: nothing outside the file says its length.
//!
//! A retirement rewrites the file (larry#792): the new one is made as `<file>.next`, synced and
//! renamed over it, so a kill leaves the old file or the new one. The store's `continue_with`
//! would keep every superseded file (logicalworks-crates#1180). The answers of retired runs
//! are rows of `<file>.retired`, whose seal the new file holds (larry#786).

use std::path::{Path, PathBuf};

use crate::contracts::ids::WorkerId;
use lgwks_runtime::kernel::journal::{DurabilityPromise, MAX_JOURNAL_EVENTS, RecordJournal};
use lgwks_std::hash::Digest;

mod claim;
mod record;
mod rewrite;

use super::key::{JournalKey, TAG_BYTES};
use super::{JournalEntry, all_but};
use crate::runtime::error::RuntimeError;
pub(super) use record::Held;
use record::{Written, decode, encode};

/// The first byte of a keyed record. The records written before the key are
/// JSON objects, so none of them starts with it.
const KEYED: u8 = 1;

/// The store's byte ceiling as this journal counts it; a test holds it to
/// [`MAX_JOURNAL_BYTES`].
const STORE_BYTES: usize = 67_108_864;

/// More than the store's frame adds to a record: its length, tag, archive and
/// chain head.
const FRAMING: usize = 64;

/// The open journal file behind a [`super::Journal`].
#[derive(Debug)]
pub(super) struct Backing {
    /// The file, locked to this handle for its whole life.
    store: RecordJournal<Vec<u8>>,
    /// This process holding the file; declared after `store`, so it drops after it.
    _claim: claim::Claim,
    /// Where the file is.
    path: PathBuf,
    /// Records the index took that the file has not synced yet, in order.
    staged: Vec<Vec<u8>>,
    /// The key every record of this file is tagged under.
    key: JournalKey,
    /// The tag of the last record replayed or staged; zeros before the first.
    chain: Digest,
    /// The position the next record takes.
    next: u64,
    /// The bytes the file and the staged records take, framing included.
    bytes: usize,
    /// Whether the next sync appends and then reports its acknowledgment lost, the refusal a
    /// store gives when the bytes land and the confirmation does not (larry#182, larry#966).
    lose_ack: bool,
}

impl Backing {
    /// Opens the file at `path` and returns it with every entry it holds, in
    /// commit order, each checked against `key` and then rebuilt through its
    /// contract constructor. With `adopting`, records with no version byte
    /// ahead of every keyed record are read too, and chained as if keyed.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Durable`] when the store refuses (held by another
    /// writer, committed bytes that break the chain, a ceiling, the device),
    /// [`RuntimeError::JournalUnauthenticated`] for the first record that is
    /// neither keyed under `key` at its position nor adopted, and
    /// [`RuntimeError::Codec`] or [`RuntimeError::Ordering`] for a record that
    /// does not rebuild.
    pub(super) fn open(
        path: &Path,
        key: &JournalKey,
        adopting: bool,
    ) -> Result<(Self, Vec<Held>), RuntimeError> {
        let (claim, store) = rewrite::locked(path)?;
        let mut entries = Vec::with_capacity(store.committed());
        let mut chain = Digest::from_bytes([0; TAG_BYTES]);
        let mut next = 0_u64;
        let mut bytes = 0_usize;
        let mut unkeyed_may_follow = adopting;
        for item in store.replay()? {
            let item = item?;
            let refused = RuntimeError::JournalUnauthenticated { index: next };
            bytes = bytes.saturating_add(item.record().len().saturating_add(FRAMING));
            let (body, expected) = match item.record().split_first() {
                Some((&KEYED, rest)) => {
                    let Some((body, tag)) = rest.split_last_chunk::<TAG_BYTES>() else {
                        return Err(refused);
                    };
                    let expected = key.tag(next, &chain, body);
                    if Digest::from_bytes(*tag) != expected {
                        return Err(refused);
                    }
                    unkeyed_may_follow = false;
                    (body, expected)
                }
                _ if unkeyed_may_follow => {
                    let body = item.record().as_slice();
                    (body, key.tag(next, &chain, body))
                }
                _ => return Err(refused),
            };
            entries.push(decode(body)?);
            chain = expected;
            next = next.saturating_add(1);
        }
        let backing = Self {
            store,
            _claim: claim,
            path: path.to_path_buf(),
            staged: Vec::new(),
            key: key.clone(),
            chain,
            next,
            bytes,
            lose_ack: false,
        };
        Ok((backing, entries))
    }

    /// Where the answers of this file's retired runs are kept: beside it, as
    /// `<file>.retired`.
    pub(super) fn retired_path(&self) -> PathBuf {
        let mut path = self.path.clone().into_os_string();
        path.push(".retired");
        PathBuf::from(path)
    }

    /// Encodes `entry`, tags it after the record before it and stages it.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Codec`] when the entry does not encode, and
    /// [`RuntimeError::JournalFull`] or [`RuntimeError::JournalBytesFull`] at a
    /// ceiling of the store. Nothing is staged and the index has not taken the
    /// entry.
    pub(super) fn stage(
        &mut self,
        entry: &JournalEntry,
        principal: Option<WorkerId>,
    ) -> Result<(), RuntimeError> {
        self.push(&encode(entry, principal)?)
    }

    /// Tags `body` after the record before it and stages it, refused while the
    /// store can still take everything staged: a sync it cannot hold would
    /// latch the journal for good.
    fn push(&mut self, body: &[u8]) -> Result<(), RuntimeError> {
        let tag = self.key.tag(self.next, &self.chain, body);
        let record = [&[KEYED][..], body, tag.as_bytes()].concat();
        if !self.holds_under(MAX_JOURNAL_EVENTS) {
            return Err(RuntimeError::JournalFull {
                capacity: MAX_JOURNAL_EVENTS,
            });
        }
        let needed = self
            .bytes
            .saturating_add(record.len().saturating_add(FRAMING));
        if needed > STORE_BYTES {
            return Err(RuntimeError::JournalBytesFull {
                limit: STORE_BYTES,
                needed,
            });
        }
        self.staged.push(record);
        self.bytes = needed;
        self.chain = tag;
        self.next = self.next.saturating_add(1);
        Ok(())
    }

    /// Whether the file and the staged records are fewer than `records`.
    fn holds_under(&self, records: usize) -> bool {
        matches!(usize::try_from(self.next), Ok(held) if held < records)
    }

    /// Refused when the file and the staged records hold all but one `part`th of
    /// either ceiling of the store.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::JournalFull`] or [`RuntimeError::JournalBytesFull`],
    /// naming that line.
    pub(super) fn room(&self, part: usize) -> Result<(), RuntimeError> {
        let records = all_but(MAX_JOURNAL_EVENTS, part);
        if !self.holds_under(records) {
            return Err(RuntimeError::JournalFull { capacity: records });
        }
        let limit = all_but(STORE_BYTES, part);
        if self.bytes >= limit {
            return Err(RuntimeError::JournalBytesFull {
                limit,
                needed: self.bytes,
            });
        }
        Ok(())
    }

    /// How many staged records the file has not synced.
    #[cfg(test)]
    pub(super) const fn unsynced(&self) -> usize {
        self.staged.len()
    }

    /// Appends every staged record after the tail this handle holds, in one
    /// write and one sync, and returns once the store has synced them all.
    /// Nothing staged is a no-op that touches no device.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Durable`] when the store refuses or cannot say whether
    /// the bytes landed, and [`RuntimeError::DurabilityShort`] when an
    /// acknowledgment promises less than a process crash. The records stay
    /// staged on a store refusal, so every later sync refuses as well: a fact
    /// the file could not take is never reported synced. After [`Backing::lose_next_ack`],
    /// the next sync that appends reports the acknowledgment lost.
    pub(super) fn sync(&mut self) -> Result<(), RuntimeError> {
        self.append_staged()?;
        if std::mem::take(&mut self.lose_ack) {
            return Err(RuntimeError::Durable(
                lgwks_runtime::kernel::journal::JournalError::OutcomeUnknown {
                    cause: std::io::Error::other("the append's acknowledgment was lost"),
                },
            ));
        }
        Ok(())
    }

    /// Makes the next sync append what it staged and then refuse as a lost acknowledgment, so
    /// the admission order is falsified against the exact error a store gives (larry#182).
    #[cfg(test)]
    pub(super) fn lose_next_ack(&mut self) {
        self.lose_ack = true;
    }

    /// Appends the staged records and checks every acknowledgment's promise.
    ///
    /// # Errors
    ///
    /// As [`Backing::sync`].
    fn append_staged(&mut self) -> Result<(), RuntimeError> {
        if self.staged.is_empty() {
            return Ok(());
        }
        let tail = self.store.tail();
        let acks = self.store.compare_and_append_all(tail, &self.staged)?;
        // The store took them: staging them again would write them twice.
        self.staged.clear();
        if let Some(short) = acks
            .iter()
            .find(|ack| !ack.promise().meets(DurabilityPromise::ProcessCrash))
        {
            return Err(RuntimeError::DurabilityShort {
                promised: short.promise(),
            });
        }
        Ok(())
    }

    /// Whether opening took back an append a killed writer never finished.
    #[cfg(all(test, unix))]
    pub(super) fn torn_tail_repaired(&self) -> bool {
        self.store.torn_tail_repaired()
    }
}

#[cfg(test)]
#[path = "../../../tests/support/temp_dir.rs"]
mod temp_dir;

#[cfg(all(test, unix))]
mod tests {
    use crate::contracts::command::{Command, CommandContent, CommandKind};
    use crate::contracts::ids::{CommandId, TenantId};

    use lgwks_runtime::kernel::journal::{JournalError, RecordJournal};

    use super::super::{Journal, JournalKey};
    use super::{Backing, Held};
    use crate::admitted::admitted;
    use crate::runtime::error::RuntimeError;

    /// Fallible test outcome.
    type Outcome = Result<(), Box<dyn std::error::Error>>;

    use super::temp_dir::TempDir;

    /// The key the tests of this module tag under.
    const KEY: JournalKey = JournalKey::new([7; 32]);

    /// A submit command numbered `n` under the tenant `seed` derives.
    fn command(seed: u8, n: u8) -> Result<Command, RuntimeError> {
        Ok(Command::new(
            admitted(CommandId::from_bytes, [n; 16]),
            admitted(TenantId::from_bytes, [seed.saturating_add(1); 16]),
            Vec::new(),
            CommandContent::new(CommandKind::Submit, vec![seed, n].into_boxed_slice()),
        )?)
    }

    /// A journal file for `name` and `seed` inside a fresh guard directory, which the caller holds
    /// so the whole tree is removed when it drops (larry#311).
    fn fresh(
        name: &str,
        seed: u8,
    ) -> Result<(TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
        let guard = TempDir::new()?;
        let path = guard
            .path()
            .join(format!("larry-durable-{name}-{seed}.journal"));
        Ok((guard, path))
    }

    /// The whole two-entry file at `path` refuses its first record copied
    /// without the key, the same command written again with it, and another
    /// host's key.
    fn repeats_are_refused(path: &std::path::Path, seed: u8) -> Outcome {
        // A record copied by a writer that does not hold the key.
        let kept_whole = std::fs::read(path)?;
        // Read once its store has let go: Windows lets no other handle read under a lock.
        let mut replay = RecordJournal::<Vec<u8>>::open(path)?.replay()?;
        let first = replay.next().ok_or("the file holds a record")??;
        let mut store = RecordJournal::<Vec<u8>>::open(path)?;
        let repeated = first.record().clone();
        let tail = store.tail();
        store.compare_and_append(tail, &repeated)?;
        drop(store);
        let copied = Journal::open(path, 8, &KEY);
        assert!(
            matches!(
                copied,
                Err(RuntimeError::JournalUnauthenticated { index: 2 })
            ),
            "seed {seed}: a copied record is not tagged for its place: {copied:?}"
        );

        // The same command repeated by a writer that does hold the key.
        std::fs::write(path, &kept_whole)?;
        let (mut backing, held) = Backing::open(path, &KEY, false)?;
        let Some(&Held::Entry(ref first_entry, presented)) = held.first() else {
            return Err("the file holds an entry".into());
        };
        backing.stage(first_entry, presented)?;
        backing.sync()?;
        drop(backing);
        assert!(
            matches!(
                Journal::open(path, 8, &KEY),
                Err(RuntimeError::DurableRepeat { index: 2 })
            ),
            "seed {seed}: a repeated command record is refused"
        );

        // A journal another host's key tagged.
        let foreign = Journal::open(path, 8, &JournalKey::new([8; 32]));
        assert!(
            matches!(
                foreign,
                Err(RuntimeError::JournalUnauthenticated { index: 0 })
            ),
            "seed {seed}: a foreign key is refused: {foreign:?}"
        );
        Ok(())
    }

    /// One seeded drive of the ceiling, staging and corruption rules.
    fn ceiling_drive(seed: u8) -> Result<(u64, usize), Box<dyn std::error::Error>> {
        let (_guard, path) = fresh("ceiling", seed)?;
        let mut journal = Journal::open(&path, 1, &KEY)?;
        assert!(journal.is_durable(), "open attaches the file");
        assert!(!journal.clone().is_durable(), "a clone is memory-only");
        journal.accept_command(command(seed, 28)?)?;
        assert_eq!(journal.unsynced(), 1, "an accepted entry is staged");
        assert_eq!(std::fs::metadata(&path)?.len(), 0, "staging writes nothing");
        journal.sync()?;
        assert_eq!(journal.unsynced(), 0, "one sync takes every staged entry");
        let length = std::fs::metadata(&path)?.len();
        assert!(length > 0, "seed {seed}: the sync reached the file");
        assert!(
            matches!(
                journal.accept_command(command(seed, 29)?),
                Err(RuntimeError::JournalFull { capacity: 1 })
            ),
            "seed {seed}: the ceiling refuses the second command"
        );
        journal.sync()?;
        assert_eq!(
            std::fs::metadata(&path)?.len(),
            length,
            "seed {seed}: a refused append writes nothing"
        );
        drop(journal);
        let mut wide = Journal::open(&path, 3, &KEY)?;
        assert!(
            !wide.torn_tail_repaired(),
            "a clean close leaves no torn tail"
        );
        wide.accept_command(command(seed, 29)?)?;
        wide.sync()?;
        // Staged and never synced: a crash here loses an entry nobody saw.
        wide.accept_command(command(seed, 30)?)?;
        assert_eq!(wide.unsynced(), 1, "the third entry is only staged");
        drop(wide);
        assert!(
            matches!(
                Journal::open(&path, 1, &KEY),
                Err(RuntimeError::JournalFull { capacity: 1 })
            ),
            "seed {seed}: a file over the ceiling is refused"
        );
        assert_eq!(
            Journal::open(&path, 2, &KEY)?.len(),
            2,
            "the refusal kept it whole"
        );

        // A partial frame at the tail is taken back and reported.
        let whole = std::fs::read(&path)?;
        let torn = usize::from(seed % 40).saturating_add(1);
        let mut appended = whole.clone();
        appended.extend_from_slice(whole.get(..torn).ok_or("the file holds a frame")?);
        std::fs::write(&path, &appended)?;
        let repaired = Journal::open(&path, 8, &KEY)?;
        assert!(
            repaired.torn_tail_repaired(),
            "seed {seed}: the torn tail is reported"
        );
        assert_eq!(
            repaired.len(),
            2,
            "seed {seed}: every synced entry survives"
        );
        drop(repaired);

        repeats_are_refused(&path, seed)?;

        // One flipped committed byte breaks the chain and is never trimmed.
        let mut damaged = std::fs::read(&path)?;
        let middle = damaged.len().checked_div(3).ok_or("a non-empty file")?;
        let byte = damaged.get_mut(middle).ok_or("a byte to flip")?;
        *byte ^= 0x01;
        std::fs::write(&path, &damaged)?;
        let refused = Journal::open(&path, 8, &KEY);
        assert!(
            matches!(
                refused,
                Err(RuntimeError::Durable(JournalError::Corrupt(_)) | RuntimeError::Codec(_))
            ),
            "seed {seed}: a flipped byte is refused: {refused:?}"
        );
        let kept = std::fs::read(&path)?.len();
        assert_eq!(kept, damaged.len(), "seed {seed}: the file is as it was");
        std::fs::remove_file(&path)?;
        Ok((length, kept))
    }

    /// larry#75: the entry ceiling refuses before the file grows; staging
    /// writes nothing and one sync takes every staged entry; an unsynced entry
    /// never reaches the file; a torn tail is taken back and reported; a file
    /// over a ceiling, a repeated record and a flipped byte are each refused.
    /// Source: write-ahead-log group commit and recovery (crates#875).
    #[test]
    fn sim_durable_capacity_refuses_before_the_file_grows() -> Outcome {
        for seed in 0_u8..8 {
            assert_eq!(ceiling_drive(seed)?, ceiling_drive(seed)?, "seed {seed}");
        }
        Ok(())
    }
}
