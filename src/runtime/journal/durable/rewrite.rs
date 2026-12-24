//! A journal file replaced by the one its retirement leaves (larry#792).
//!
//! The new file is made beside the old one as `<file>.next`, under the same key
//! and a chain of its own, synced, and renamed over the old name; then the
//! directory is synced. A kill before the rename leaves the old file whole and a
//! partial `.next` the next open removes. A kill after it leaves the new file.

use std::path::{Path, PathBuf};

use crate::contracts::ids::WorkerId;
use lgwks_runtime::kernel::journal::{JournalError, RecordJournal};
use lgwks_std::hash::Digest;

use super::claim::{Claim, FileId, outwait};
use super::{Backing, JournalEntry, Written};
use crate::runtime::error::RuntimeError;
use crate::runtime::journal::key::TAG_BYTES;
use crate::runtime::journal::retired::Kept;

/// Where the rewrite of the file at `path` is made.
fn rewrite_path(path: &Path) -> PathBuf {
    let mut next = path.as_os_str().to_os_string();
    next.push(".next");
    PathBuf::from(next)
}

/// A device refusal as the store reports one.
fn device(error: std::io::Error) -> RuntimeError {
    RuntimeError::Durable(JournalError::Storage(error))
}

/// Removes a rewrite that never took its file's place.
fn discard(next: &Path) -> Result<(), RuntimeError> {
    match std::fs::remove_file(next) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(device(error)),
    }
}

/// Which file `path` names, or `None` when it names none.
#[cfg(unix)]
fn identity(path: &Path) -> Result<Option<FileId>, RuntimeError> {
    use std::os::unix::fs::MetadataExt as _;
    match std::fs::metadata(path) {
        Ok(found) => Ok(Some((found.dev(), found.ino()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(device(error)),
    }
}

/// The platform gives no file identity, so a second opener racing a rewrite is
/// not detected here, as the estate's own durable replace is not.
#[cfg(not(unix))]
fn identity(path: &Path) -> Result<Option<FileId>, RuntimeError> {
    std::fs::exists(path).map_err(device).map(|_| None)
}

/// Refused when a writer's rewrite replaced the file between the look at it
/// `before` the open and the one `after`: the handle may hold the replaced file.
fn unmoved(path: &Path, before: Option<FileId>, after: Option<FileId>) -> Result<(), RuntimeError> {
    if before.is_some() && before != after {
        return Err(RuntimeError::Durable(JournalError::Locked {
            path: path.display().to_string(),
        }));
    }
    Ok(())
}

/// A locked store and its claim, declared claim first so the store drops before it.
pub(super) type ClaimedStore = (Claim, RecordJournal<Vec<u8>>);

/// The store at `path`, locked and claimed. A lock that may be the copy a forked child of this
/// process has not let go of yet is tried again while `path` names the same file (larry#1057).
fn claimed(path: &Path) -> Result<ClaimedStore, RuntimeError> {
    let before = identity(path)?;
    loop {
        match RecordJournal::<Vec<u8>>::open(path) {
            Ok(store) => return Ok((Claim::take(identity(path)?), store)),
            Err(error @ JournalError::Locked { .. }) => {
                let same = matches!(identity(path), Ok(now) if now == before);
                if !(same && outwait(before)) {
                    return Err(error.into());
                }
            }
            Err(error) => {
                // The store may have held the lock before it refused the bytes, so this is a
                // close too. A file that cannot be looked at adds nothing to the refusal.
                if let Ok(file) = identity(path) {
                    drop(Claim::take(file));
                }
                return Err(error.into());
            }
        }
    }
}

/// The store at `path`, locked, with no rewrite left beside it.
pub(super) fn locked(path: &Path) -> Result<ClaimedStore, RuntimeError> {
    let before = identity(path)?;
    let (claim, store) = claimed(path)?;
    unmoved(path, before, identity(path)?)?;
    // The lock on the file is held, so no rewrite of it is under way.
    discard(&rewrite_path(path))?;
    Ok((claim, store))
}

/// Makes the rename onto `path` durable.
fn sync_parent(path: &Path) -> Result<(), RuntimeError> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        Some(_) | None => Path::new("."),
    };
    crate::sync_directory(parent).map_err(device)
}

/// The most bytes a rewrite stages before it writes them, so its buffers do not
/// grow with the file.
const WRITTEN_AT: usize = 4_194_304;

impl Backing {
    /// Stages one record of what a rewrite keeps.
    fn keep(&mut self, kept: &Kept) -> Result<(), RuntimeError> {
        self.push(&lgwks_std::json::to_vec(&Written::Kept(kept))?)
    }

    /// Writes what is staged once [`WRITTEN_AT`] more bytes of a new file are,
    /// `written` being how many it held after the last write.
    fn flush(&mut self, written: &mut usize) -> Result<(), RuntimeError> {
        if self.bytes.saturating_sub(*written) >= WRITTEN_AT {
            self.sync()?;
            *written = self.bytes;
        }
        Ok(())
    }

    /// Puts a new file in this one's place: `kept`, then every entry of `held`
    /// at its own sequence, the last sequence given out being `issued`. The new
    /// file is synced before it takes the name, so a kill leaves one whole file.
    ///
    /// # Errors
    ///
    /// As [`Backing::stage`] and [`Backing::sync`], and
    /// [`RuntimeError::Durable`] when the device refuses the new file or its
    /// rename. The old file is untouched until the rename.
    pub(in crate::runtime::journal) fn rewrite<'a>(
        &mut self,
        kept: &[Kept],
        held: impl Iterator<Item = (&'a JournalEntry, Option<WorkerId>, usize)>,
        issued: usize,
    ) -> Result<(), RuntimeError> {
        let next = rewrite_path(&self.path);
        discard(&next)?;
        let (claim, store) = claimed(&next)?;
        let mut fresh = Self {
            store,
            _claim: claim,
            path: self.path.clone(),
            staged: Vec::new(),
            key: self.key.clone(),
            chain: Digest::from_bytes([0; TAG_BYTES]),
            next: 0,
            bytes: 0,
            lose_ack: false,
        };
        let mut written = 0_usize;
        for record in kept {
            fresh.keep(record)?;
            fresh.flush(&mut written)?;
        }
        let mut last = 0_usize;
        for (entry, principal, sequence) in held {
            let before = sequence.saturating_sub(1);
            if before != last {
                fresh.keep(&Kept::Issued(before))?;
            }
            fresh.stage(entry, principal)?;
            fresh.flush(&mut written)?;
            last = sequence;
        }
        if issued != last {
            fresh.keep(&Kept::Issued(issued))?;
        }
        fresh.sync()?;
        std::fs::rename(&next, &self.path).map_err(device)?;
        sync_parent(&self.path)?;
        fresh.lose_ack = self.lose_ack;
        // The old handle drops here, and with it the lock on the replaced file.
        *self = fresh;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::contracts::event::{Event, EventKind, EventSequence};
    use crate::contracts::ids::{RunId, TenantId};
    use lgwks_runtime::kernel::journal::{JournalError, MAX_JOURNAL_BYTES, MAX_JOURNAL_EVENTS};

    #[cfg(unix)]
    use lgwks_std::seeded::Seeded;

    use super::{WRITTEN_AT, unmoved};
    #[cfg(unix)]
    use super::{identity, locked, outwait};
    use crate::admitted::admitted;
    use crate::runtime::error::RuntimeError;
    #[cfg(unix)]
    use crate::runtime::journal::Journal;
    use crate::runtime::journal::durable::temp_dir::TempDir;
    use crate::runtime::journal::durable::{Backing, STORE_BYTES};
    use crate::runtime::journal::{JournalEntry, JournalKey, all_but};

    /// Fallible test outcome.
    type Outcome = Result<(), Box<dyn std::error::Error>>;

    /// The key the files here are tagged under.
    const KEY: JournalKey = JournalKey::new([9; 32]);

    /// The `at`th fact of one run, with `bytes` payload bytes.
    fn fact(at: u64, bytes: usize) -> Result<Event, Box<dyn std::error::Error>> {
        Ok(Event::new(
            admitted(TenantId::from_bytes, [1; 16]),
            admitted(RunId::from_bytes, [2; 16]),
            EventSequence::new(at),
            Vec::new(),
            EventKind::CommandAccepted,
            vec![7; bytes].into_boxed_slice(),
        )?)
    }

    /// The file's own count of its bytes.
    #[cfg(unix)]
    fn counted(journal: &Journal) -> Option<usize> {
        journal.durable.as_ref().map(|backing| backing.bytes)
    }

    /// larry#792: what the journal counts never passes what the real store can
    /// hold, so a file at its byte ceiling refuses typed, syncs what it took,
    /// is pressed from four fifths and reopens with the same count.
    #[cfg(unix)]
    #[test]
    fn sim_a_file_at_its_stores_byte_ceiling_refuses_typed_and_is_not_latched() -> Outcome {
        let guard = TempDir::new()?;
        let path = guard.path().join("full.journal");
        let mut journal = Journal::open(&path, 65_536, &KEY)?;
        let mut at = EventSequence::FIRST.value();
        let mut pressed_at = None;
        let refusal = loop {
            match journal.record(fact(at, 16_384)?) {
                Ok(_) => at = at.saturating_add(1),
                Err(error) => break error,
            }
            if pressed_at.is_none() && journal.is_pressed() {
                pressed_at = counted(&journal);
            }
        };
        assert!(
            matches!(refusal, RuntimeError::JournalBytesFull { limit: STORE_BYTES, needed }
                if needed > STORE_BYTES),
            "{refusal:?}"
        );
        let line = all_but(STORE_BYTES, 5);
        assert!(
            pressed_at.is_some_and(|bytes| bytes >= line && bytes < line.saturating_add(65_536)),
            "{pressed_at:?} against {line}"
        );
        journal.sync()?;
        journal.sync()?;
        assert!(std::fs::metadata(&path)?.len() <= MAX_JOURNAL_BYTES);
        let (held, bytes) = (journal.len(), counted(&journal));
        drop(journal);
        let reopened = Journal::open(&path, 65_536, &KEY)?;
        assert_eq!((reopened.len(), counted(&reopened)), (held, bytes));
        Ok(())
    }

    /// A rewrite writes what it staged once [`WRITTEN_AT`] more bytes are, so
    /// its buffers stay bounded however long the file is.
    #[test]
    fn sim_a_rewrite_writes_in_bounded_chunks() -> Outcome {
        let guard = TempDir::new()?;
        let path = guard.path().join("chunks.journal");
        let (mut backing, _) = Backing::open(&path, &KEY, false)?;
        let entry = JournalEntry::Event(fact(EventSequence::FIRST.value(), 16_384)?);
        let mut written = 0_usize;
        while backing.bytes < WRITTEN_AT {
            let staged = backing.unsynced();
            backing.stage(&entry, None)?;
            backing.flush(&mut written)?;
            if backing.bytes < WRITTEN_AT {
                assert_eq!((backing.unsynced(), written), (staged.saturating_add(1), 0));
            }
        }
        assert_eq!((backing.unsynced(), written), (0, backing.bytes));
        backing.stage(&entry, None)?;
        backing.flush(&mut written)?;
        assert_eq!(backing.unsynced(), 1, "the next chunk starts empty");
        Ok(())
    }

    /// The chunk bound is exact: a rewrite one byte short of [`WRITTEN_AT`] keeps
    /// staging, and one at it writes everything staged.
    #[test]
    fn a_rewrite_writes_exactly_at_its_chunk_bound() -> Outcome {
        let guard = TempDir::new()?;
        let path = guard.path().join("bound.journal");
        let (mut backing, _) = Backing::open(&path, &KEY, false)?;
        let entry = JournalEntry::Event(fact(EventSequence::FIRST.value(), 1)?);
        backing.stage(&entry, None)?;
        let mut written = 0_usize;
        backing.bytes = WRITTEN_AT.saturating_sub(1);
        backing.flush(&mut written)?;
        assert_eq!(
            (backing.unsynced(), written),
            (1, 0),
            "one byte short waits"
        );
        backing.bytes = WRITTEN_AT;
        backing.flush(&mut written)?;
        assert_eq!(
            (backing.unsynced(), written),
            (0, WRITTEN_AT),
            "the bound writes"
        );
        Ok(())
    }

    /// Each ceiling of the store is refused exactly at it, and the reserve line
    /// exactly at four fifths.
    #[test]
    fn sim_each_store_ceiling_is_refused_exactly_at_it() -> Outcome {
        let guard = TempDir::new()?;
        let path = guard.path().join("lines.journal");
        let (mut backing, _) = Backing::open(&path, &KEY, false)?;
        let entry = JournalEntry::Event(fact(EventSequence::FIRST.value(), 1)?);
        backing.stage(&entry, None)?;
        let one = backing.bytes;

        backing.bytes = STORE_BYTES.saturating_sub(one);
        backing.stage(&entry, None)?;
        assert_eq!(backing.bytes, STORE_BYTES);
        backing.bytes = STORE_BYTES.saturating_sub(one).saturating_add(1);
        let over = backing.stage(&entry, None);
        assert!(
            matches!(over, Err(RuntimeError::JournalBytesFull { .. })),
            "{over:?}"
        );

        let bytes = all_but(STORE_BYTES, 5);
        backing.bytes = bytes.saturating_sub(1);
        backing.room(5)?;
        backing.bytes = bytes;
        let warned = backing.room(5);
        assert!(
            matches!(warned, Err(RuntimeError::JournalBytesFull { limit, .. }) if limit == bytes),
            "{warned:?}"
        );

        backing.bytes = 0;
        let records = u64::try_from(all_but(MAX_JOURNAL_EVENTS, 5))?;
        backing.next = records.saturating_sub(1);
        backing.room(5)?;
        backing.next = records;
        let warned = backing.room(5);
        assert!(
            matches!(warned, Err(RuntimeError::JournalFull { .. })),
            "{warned:?}"
        );
        let last = u64::try_from(MAX_JOURNAL_EVENTS)?;
        backing.next = last.saturating_sub(1);
        backing.stage(&entry, None)?;
        let over = backing.stage(&entry, None);
        assert!(
            matches!(
                over,
                Err(RuntimeError::JournalFull {
                    capacity: MAX_JOURNAL_EVENTS
                })
            ),
            "{over:?}"
        );
        Ok(())
    }

    /// larry#1057: a close, a refusal of the bytes and a rewrite each leave the file to be waited
    /// for, and a handle that is open leaves it a writer's.
    #[cfg(unix)]
    #[test]
    fn sim_every_way_a_file_is_let_go_opens_its_window() -> Outcome {
        for seed in 0_u64..8 {
            let mut draw = Seeded::from_seed(seed);
            let guard = TempDir::new()?;
            let path = guard.path().join("let-go.journal");
            let (mut backing, _) = Backing::open(&path, &KEY, false)?;
            let held = draw.below(4)?.saturating_add(1);
            for at in 0..held {
                let at = EventSequence::FIRST.value().saturating_add(at);
                backing.stage(&JournalEntry::Event(fact(at, 64)?), None)?;
            }
            backing.sync()?;
            assert!(!outwait(identity(&path)?), "seed {seed}: held here");
            drop(backing);
            assert!(outwait(identity(&path)?), "seed {seed}: closed here");

            let (mut backing, _) = Backing::open(&path, &KEY, false)?;
            let replaced = identity(&path)?;
            backing.rewrite(&[], std::iter::empty(), 1)?;
            assert_ne!(identity(&path)?, replaced, "seed {seed}: a new file");
            assert!(
                !outwait(identity(&path)?),
                "seed {seed}: the new file is held"
            );
            drop(backing);
            assert!(outwait(identity(&path)?), "seed {seed}: and let go");

            // A file no handle was ever open on, refused for its bytes under the lock.
            let bad = guard.path().join("bad.journal");
            let mut bytes = std::fs::read(&path)?;
            let middle = bytes.len().checked_div(2).ok_or("a file")?;
            *bytes.get_mut(middle).ok_or("a byte")? ^= 1;
            std::fs::write(&bad, &bytes)?;
            assert!(!outwait(identity(&bad)?), "seed {seed}: never held here");
            let refused = locked(&bad);
            assert!(
                matches!(
                    refused,
                    Err(RuntimeError::Durable(JournalError::Corrupt(_)))
                ),
                "seed {seed}: {refused:?}"
            );
            assert!(outwait(identity(&bad)?), "seed {seed}: refused is let go");
        }
        Ok(())
    }

    /// larry#792: a file replaced between the look and the open is refused as
    /// held by its writer, and a file the open itself made is not.
    #[test]
    fn sim_a_replaced_file_is_refused_and_a_new_one_is_not() {
        let path = Path::new("a.journal");
        for before in 1_u64..64 {
            for (after, moved) in [
                (Some((1, before)), false),
                (Some((1, 0)), true),
                (None, true),
            ] {
                let seen = unmoved(path, Some((1, before)), after);
                assert_eq!(
                    matches!(
                        seen,
                        Err(RuntimeError::Durable(JournalError::Locked { .. }))
                    ),
                    moved,
                    "{before} {after:?}"
                );
            }
            assert!(unmoved(path, None, Some((1, before))).is_ok(), "{before}");
        }
    }

    /// The journal counts toward the byte ceiling its store has.
    #[test]
    fn the_counted_ceiling_is_the_stores() {
        assert_eq!(u64::try_from(STORE_BYTES), Ok(MAX_JOURNAL_BYTES));
    }
}
