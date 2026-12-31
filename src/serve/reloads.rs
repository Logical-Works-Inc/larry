//! When a running host reads its keys, on a thread of its own: at SIGHUP, when an older copy took
//! the store's place, and again by itself after a read that failed (larry#1085, ADR 0269). Windows
//! has no SIGHUP, so there a key command is read by itself too (larry#1091, ADR 0275). A read
//! may wait for whoever holds the store, so the signals are waited for elsewhere and a stop
//! leaves a read under way behind: it swaps a snapshot nobody asks any more, and SQLite's log
//! covers a process that ends in the middle of a write.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lgwks_deps::sqlite::SqliteError;
use lgwks_deps::storefront::rusqlite::ErrorCode;

use super::observe::Observed;
use super::watch::{Seen, StoreWatch};
use super::{Keys, ServeError, Wake, forget, reload};
use crate::executor::{Epoch, ExecError, RestoreError, Stamp, probe, stamps};

/// The pause after the first failed read.
const FIRST_PAUSE: Duration = Duration::from_secs(1);

/// The longest pause between two reads.
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

/// What a failed read says about the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// Somebody else held the store: the next read may do.
    Passing,
    /// The store is refused for what it is: a read of the same bytes ends the same way.
    Refused,
    /// The error does not tell, as a full disk or no descriptor left: asked again at the slow end.
    Unknown,
}

impl Cause {
    /// The cause of an error that is known to pass or known to stay.
    const fn told(passes: bool, stays: bool) -> Self {
        if passes {
            Self::Passing
        } else if stays {
            Self::Refused
        } else {
            Self::Unknown
        }
    }

    /// What `refused` says.
    fn of(refused: &ServeError) -> Self {
        if let ServeError::Store(ref cause) = *refused {
            return Self::of_store(cause);
        }
        // The store was read whole and its rows are what is wrong; a poisoned snapshot stays so.
        Self::told(
            false,
            matches!(
                *refused,
                ServeError::KeyCap { .. } | ServeError::Digest { .. } | ServeError::Snapshot { .. }
            ),
        )
    }

    /// What an error of the store says.
    fn of_store(refused: &ExecError) -> Self {
        if let ExecError::Sql(ref cause) = *refused {
            return Self::of_code(cause.sqlite_error_code());
        }
        if let ExecError::KeyStore(ref cause)
        | ExecError::StateDir(ref cause)
        | ExecError::Restore(RestoreError::State(ref cause)) = *refused
        {
            return Self::of_io(cause.kind());
        }
        Self::told(
            matches!(*refused, ExecError::Restore(RestoreError::InUse)),
            matches!(
                *refused,
                ExecError::StoreOverwritten { .. }
                    | ExecError::Ledger(SqliteError::Downgrade { .. })
            ),
        )
    }

    /// What SQLite's code says.
    const fn of_code(code: Option<ErrorCode>) -> Self {
        Self::told(
            matches!(
                code,
                Some(
                    ErrorCode::DatabaseBusy
                        | ErrorCode::DatabaseLocked
                        | ErrorCode::FileLockingProtocolFailed
                )
            ),
            matches!(
                code,
                Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
            ),
        )
    }

    /// What the system says. A refusal does not tell which file it is about: the store, its folder or a
    /// lock file beside it, whose change no look would see. So it is asked again at the slow end.
    const fn of_io(kind: io::ErrorKind) -> Self {
        Self::told(
            matches!(
                kind,
                io::ErrorKind::WouldBlock
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::Interrupted
                    | io::ErrorKind::ResourceBusy
            ),
            false,
        )
    }
}

/// A host with no keys since a read failed, and when it reads again.
#[derive(Debug, Clone, Copy)]
struct Outage {
    /// What the last read failed for.
    cause: Cause,
    /// The pause after that read.
    pause: Duration,
    /// When the pause ends.
    due: Instant,
}

impl Outage {
    /// The outage after a read that failed for `cause` at `now`: the pause doubles from the one of
    /// `before` up to [`LONGEST_PAUSE`].
    fn after(before: Option<&Self>, cause: Cause, now: Instant) -> Self {
        let pause = match (cause, before) {
            (Cause::Unknown, _) => LONGEST_PAUSE,
            (Cause::Passing | Cause::Refused, Some(before)) => {
                before.pause.saturating_mul(2).min(LONGEST_PAUSE)
            }
            (Cause::Passing | Cause::Refused, None) => FIRST_PAUSE,
        };
        Self {
            cause,
            pause,
            due: later(now, pause),
        }
    }

    /// Whether the store is read again at `now`. One refused for what it is must have `changed`
    /// too, which is asked only once the pause is over.
    fn is_due(&self, now: Instant, changed: impl FnOnce() -> bool) -> bool {
        now >= self.due && (self.cause != Cause::Refused || changed())
    }
}

/// The instant `by` after `start`, or `start` where the clock counts no further.
fn later(start: Instant, by: Duration) -> Instant {
    let mut due = start;
    if let Some(reached) = start.checked_add(by) {
        due = reached;
    }
    due
}

/// The store as a failed read found it.
#[derive(Debug)]
struct Found {
    /// The stamps of its file and log before the read, `None` when they could not be read.
    files: Option<(Stamp, Option<Stamp>)>,
    /// The state of its keys, when it was read whole and its key rows were refused. Such a read
    /// writes to the store's log, so there the files alone would tell a change each time.
    keys: Option<Epoch>,
}

impl Found {
    /// The stamps of the store at `database` and its log, `None` when they cannot be read.
    fn files(database: &Path) -> Option<(Stamp, Option<Stamp>)> {
        stamps(database).ok()
    }

    /// Whether the store at `database` is another than the one found. A store with no stamp may be.
    fn changed(&mut self, database: &Path) -> bool {
        let files = Self::files(database);
        if files.is_some() && files == self.files {
            return false;
        }
        let Some(keys) = self.keys else {
            return true;
        };
        match probe(database) {
            Ok(now) if now == keys => {
                self.files = files;
                false
            }
            Ok(_) => true,
            // Somebody holds it: the next look asks again.
            Err(cause) => Cause::of_store(&cause) != Cause::Passing,
        }
    }
}

/// Reads the keys in `state`'s store into `snapshot`, with the store as it was before that.
fn read(snapshot: &RwLock<Keys>, state: &str) -> (Result<usize, ServeError>, Found) {
    let database = Path::new(state).join("executor.db");
    let found = Found {
        files: Found::files(&database),
        keys: None,
    };
    let rows = |outcome: &Result<usize, ServeError>| {
        matches!(
            *outcome,
            Err(ServeError::KeyCap { .. } | ServeError::Digest { .. })
        )
    };
    let outcome = reload(snapshot, state);
    if !rows(&outcome) {
        return (outcome, found);
    }
    let Ok(keys) = probe(&database) else {
        return (outcome, found);
    };
    // Read once more, so that a key command in between is seen by this read or by the next look.
    let outcome = reload(snapshot, state);
    let keys = rows(&outcome).then_some(keys);
    (outcome, Found { keys, ..found })
}

/// The keys of a running host and what it reads them from.
struct Reader {
    /// The state directory.
    state: Box<str>,
    /// The keys the authenticator reads.
    snapshot: Arc<RwLock<Keys>>,
    /// Told of each reload.
    observed: Arc<Observed>,
    /// Whether a key command is read with no signal, as on Windows. Elsewhere it waits for SIGHUP
    /// (ADR 0040).
    follows: bool,
    /// Set while the last read failed, with the store as it was found.
    outage: Option<(Outage, Found)>,
}

impl Reader {
    /// Looks at the store at each wake until the host drops the other end; `asked` is set when
    /// one of them is a SIGHUP.
    fn read(mut self, wakes: Receiver<()>, asked: &AtomicBool) {
        let state = self.state.clone();
        let mut watch = StoreWatch::new(&state);
        for () in wakes {
            let asked = asked.swap(false, Ordering::AcqRel);
            self.look(&mut watch, asked);
        }
    }

    /// One look: reads the keys when `asked`, when an older copy took the store's place, when a key
    /// command changed them and no signal says so, or when a failed read is due again. It is one read
    /// and one line however many commands came since the last look, and a command that lands while a
    /// read runs is seen by the next: the read noted the state of the keys before it took them. A read
    /// that fails as the one before says nothing.
    fn look(&mut self, watch: &mut StoreWatch<'_>, asked: bool) {
        let database = Path::new(&*self.state).join("executor.db");
        let reads = asked
            || match self.outage {
                // A read would make a store that is not there, under whoever is putting it back.
                Some((outage, ref mut found)) => {
                    database.exists() && outage.is_due(Instant::now(), || found.changed(&database))
                }
                None => match watch.look(&self.snapshot) {
                    Seen::Same => false,
                    Seen::Changed => self.follows,
                    Seen::Replaced => {
                        forget(&self.snapshot);
                        true
                    }
                },
            };
        if !reads {
            return;
        }
        let (outcome, found) = read(&self.snapshot, &self.state);
        let before = self
            .outage
            .take()
            .filter(|_| !asked)
            .map(|(outage, _)| outage);
        let outage = outcome
            .as_ref()
            .err()
            .map(|cause| Outage::after(before.as_ref(), Cause::of(cause), Instant::now()));
        self.outage = outage.map(|outage| (outage, found));
        let said = before
            .zip(outage)
            .is_some_and(|(before, now)| before.cause == now.cause);
        if !said {
            self.observed.totals();
            self.observed.reloaded(&outcome);
        }
    }
}

/// The thread that reads the keys, seen from the one that waits for the signals.
pub(super) struct Reloads {
    /// Wakes the thread. One place is enough: a wake that finds it taken is answered by that one.
    wakes: SyncSender<()>,
    /// Whether SIGHUP asked for a read the thread has not begun.
    asked: Arc<AtomicBool>,
    /// The thread.
    handle: JoinHandle<()>,
}

impl Reloads {
    /// Starts the thread over the store in `state`.
    ///
    /// # Errors
    ///
    /// [`ServeError::Watcher`] when the thread cannot start.
    pub(super) fn start(
        state: &str,
        snapshot: &Arc<RwLock<Keys>>,
        observed: &Arc<Observed>,
    ) -> Result<Self, ServeError> {
        let (wakes, woken) = mpsc::sync_channel(1);
        let asked = Arc::new(AtomicBool::new(false));
        let reader = Reader {
            state: Box::from(state),
            snapshot: Arc::clone(snapshot),
            observed: Arc::clone(observed),
            follows: cfg!(windows),
            outage: None,
        };
        let asks = Arc::clone(&asked);
        let handle = std::thread::Builder::new()
            .name(String::from("serve-keys"))
            .spawn(move || reader.read(woken, &asks))
            .map_err(|cause| ServeError::Watcher {
                cause: cause.to_string(),
            })?;
        Ok(Self {
            wakes,
            asked,
            handle,
        })
    }

    /// Passes `wake` on without waiting; `false` when the thread is gone, so no copy put over the
    /// store would be seen any more.
    pub(super) fn wake(&self, wake: Wake) -> bool {
        if wake == Wake::Reload {
            self.asked.store(true, Ordering::Release);
        }
        !matches!(self.wakes.try_send(()), Err(TrySendError::Disconnected(())))
    }

    /// Lets the thread end, and waits for it only when it has.
    ///
    /// # Errors
    ///
    /// [`ServeError::Watcher`] when it panicked.
    pub(super) fn finish(self) -> Result<(), ServeError> {
        drop(self.wakes);
        if !self.handle.is_finished() {
            return Ok(());
        }
        self.handle.join().map_err(|panic| ServeError::Watcher {
            cause: crate::panic_text(&*panic),
        })
    }
}

/// Key commands beside a host with no SIGHUP, and beside one with it.
#[cfg(test)]
#[path = "sim_reloads.rs"]
mod sim;

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::RwLock;
    use std::time::{Duration, Instant};

    use lgwks_deps::sqlite::SqliteError;
    use lgwks_deps::storefront::rusqlite::{self, ffi};

    use super::super::{Keys, issue_key, store_env};
    use super::read;
    use super::{Cause, Outage, later};
    use crate::executor::{ExecError, RestoreError};
    use crate::serve::ServeError;

    /// A clock moved by hand: each look a second after the last, as the host's are, over a store
    /// that is refused each time. Gives the seconds the store was read at.
    fn read_at(cause: Cause, store: impl Fn(u64) -> u64, seconds: u64) -> Vec<u64> {
        let start = Instant::now();
        let mut reads = Vec::new();
        let mut read = store(0);
        let mut outage = Outage::after(None, cause, start);
        for second in 1..=seconds {
            let now = later(start, Duration::from_secs(second));
            let seen = store(second);
            if outage.is_due(now, || seen != read) {
                reads.push(second);
                read = seen;
                outage = Outage::after(Some(&outage), cause, now);
            }
        }
        reads
    }

    #[test]
    fn the_pause_doubles_from_a_second_to_the_bound_and_stays_there() {
        assert_eq!(
            read_at(Cause::Passing, |_| 7, 130),
            [1, 3, 7, 15, 31, 61, 91, 121]
        );
        assert_eq!(read_at(Cause::Unknown, |_| 7, 95), [30, 60, 90]);
    }

    #[test]
    fn a_store_refused_for_what_it_is_is_read_again_only_when_it_changed() {
        assert!(read_at(Cause::Refused, |_| 7, 10_000).is_empty());
        assert_eq!(
            read_at(Cause::Refused, |second| u64::from(second >= 500), 10_000),
            [500],
            "one change is one read"
        );
        assert_eq!(
            read_at(Cause::Refused, |second| second, 70),
            [1, 3, 7, 15, 31, 61],
            "a store that never rests keeps the pause"
        );
    }

    #[test]
    fn each_error_of_a_read_has_its_cause() {
        let sql =
            |code: i32| ExecError::Sql(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None));
        let turn = |kind: io::ErrorKind| ExecError::Restore(RestoreError::State(kind.into()));
        let store = |kind: io::ErrorKind| ExecError::KeyStore(kind.into());
        for (refused, cause) in [
            (sql(ffi::SQLITE_BUSY), Cause::Passing),
            (sql(ffi::SQLITE_LOCKED), Cause::Passing),
            (sql(ffi::SQLITE_PROTOCOL), Cause::Passing),
            (turn(io::ErrorKind::WouldBlock), Cause::Passing),
            (turn(io::ErrorKind::TimedOut), Cause::Passing),
            (turn(io::ErrorKind::ResourceBusy), Cause::Passing),
            (sql(ffi::SQLITE_NOTADB), Cause::Refused),
            (sql(ffi::SQLITE_CORRUPT), Cause::Refused),
            (store(io::ErrorKind::PermissionDenied), Cause::Unknown),
            (turn(io::ErrorKind::PermissionDenied), Cause::Unknown),
            (
                ExecError::StoreOverwritten {
                    store: "executor.db".into(),
                },
                Cause::Refused,
            ),
            (
                ExecError::Ledger(SqliteError::Downgrade {
                    found: 99,
                    wanted: 25,
                }),
                Cause::Refused,
            ),
            (sql(ffi::SQLITE_CANTOPEN), Cause::Unknown),
            (sql(ffi::SQLITE_FULL), Cause::Unknown),
            (store(io::ErrorKind::NotFound), Cause::Unknown),
            (ExecError::StateDirUnset, Cause::Unknown),
        ] {
            let refused = ServeError::Store(refused);
            assert_eq!(Cause::of(&refused), cause, "{refused}");
        }
        let past = ServeError::KeyCap { count: 2, cap: 1 };
        assert_eq!(Cause::of(&past), Cause::Refused);
    }

    /// A store read whole whose key row is damaged: the host's own reads and looks, which write to
    /// its log, are never taken for a change, and a key command is.
    #[test]
    fn only_a_key_command_changes_a_store_refused_for_its_key_rows()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = crate::executor::sim_tree::scratch("serve-reloads")?;
        let state = root.join("state").display().to_string();
        let store = root.join("state/executor.db");
        let env = store_env(&state);
        issue_key(&env, "acme")?;
        let writer = rusqlite::Connection::open(&store)?;
        writer.execute("UPDATE tenant_keys SET digest = ?1", ["z".repeat(64)])?;
        drop(writer);
        let snapshot = RwLock::new(Keys::from_digests(std::collections::BTreeMap::new()));
        for _ in 0..3 {
            let (refused, mut found) = read(&snapshot, &state);
            assert!(
                matches!(refused, Err(ServeError::Digest { .. })),
                "{refused:?}"
            );
            assert!(!found.changed(&store) && !found.changed(&store));
        }
        let (_, mut found) = read(&snapshot, &state);
        issue_key(&env, "acme")?;
        assert!(found.changed(&store), "the key was issued again");
        let (opened, _) = read(&snapshot, &state);
        assert_eq!(opened?, 1);
        Ok(())
    }
}
