//! The store's opened, migrated connections, kept per store and leased to one caller at a
//! time (larry#910). The estate has no pool (logicalworks-crates#1212); this module is the one
//! owner of the `parking_lot` edge, whose owned guard is the lease, until it does.
//!
//! A new connection reads and parses the whole schema of `executor.db`, and every
//! allocation of that parse takes SQLite's global memory mutex. Under `larry serve` that was
//! half of each request's command time (`Ledger::open` 51.6%, `sqlite3Init` 38.5%). The
//! shelves are a value their owner passes in: `larry serve` holds one for the process and
//! hands it to each request's settings, so no state is shared by accident. A lease is an
//! owned guard: dropping the ledger hands its connection back. Nothing waits for a
//! connection: a store with no idle one opens a new one, which joins the shelf while it has
//! room. A shelf is for one file: a store removed and made again at its path is a new file,
//! and its old connections are never served (CWE-672). A file written over in place is the same
//! file, so a lease whose file changed is judged by `epochs` before it is served (larry#1052).

use std::fs::File;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use lgwks_deps::storefront::rusqlite::{self, Connection};
use lgwks_std::fs;
use parking_lot::{ArcMutexGuard, Mutex, RawMutex};

use super::epochs::{Asker, Epoch, Stamp};
use crate::executor::ExecError;
use crate::faults::{Fault, Faults};

/// Connections one store keeps, leased and idle: `larry serve` runs 32 hosts at once, each
/// holding a ledger at a time.
pub(super) const PER_STORE: usize = 32;

/// Stores that keep a shelf: the tenant state directories one owner serves at once.
pub(super) const STORES: usize = 16;

/// An open connection with what is known of its file.
pub(super) struct Opened {
    /// The connection.
    conn: Connection,
    /// The file as it was when this connection was last judged against it, and the keys' epoch.
    pub(super) judged: Option<(Stamp, Epoch)>,
    /// The store's lock, held shared while the connection is open, so no restore swaps the
    /// file under it.
    pub(super) hold: Option<File>,
    /// The log as it was when this connection last checkpointed all of it.
    pub(super) trimmed: Option<Stamp>,
}

impl From<Connection> for Opened {
    fn from(conn: Connection) -> Self {
        Self {
            conn,
            judged: None,
            hold: None,
            trimmed: None,
        }
    }
}

impl Deref for Opened {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.conn
    }
}

/// A leased connection; dropping it hands the connection back.
pub(super) type Lease = ArcMutexGuard<RawMutex, Opened>;

/// One connection on a shelf.
type Slot = Arc<Mutex<Opened>>;

/// What one look at a shelf finds: an idle connection in autocommit, the stale connections
/// taken off it, and the idle ones a dropped ledger left in a transaction.
type Checkout = (Option<Lease>, Vec<Slot>, Vec<(Lease, Slot)>);

/// Which file a connection was opened on: its identity and, where the file system keeps it, the
/// birth time, so a store made again on a reused number is a different file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileId {
    /// The file on its volume.
    file: fs::FileId,
    /// The birth time; a file system without one leaves it out.
    born: Option<SystemTime>,
}

impl FileId {
    /// The identity and the stamp of the file at `path`, both of one file: a file renamed over it
    /// between the reads has them read again. On Unix never a descriptor: closing one drops every
    /// lock SQLite holds on the file for this process (SQLite "How To Corrupt An SQLite
    /// Database File", 2.2).
    ///
    /// # Errors
    ///
    /// A file that cannot be asked, and a file system that names no file.
    pub(super) fn at(path: &Path) -> io::Result<(FileId, Stamp)> {
        let mut file = fs::FileId::at(path)?;
        loop {
            let meta = std::fs::metadata(path)?;
            let now = fs::FileId::at(path)?;
            if now != file {
                file = now;
                continue;
            }
            // A file system with no birth time leaves the identity to decide alone.
            let born = match meta.created() {
                Ok(at) => Some(at),
                Err(missing) if missing.kind() == io::ErrorKind::Unsupported => None,
                Err(error) => return Err(error),
            };
            return Ok((FileId { file, born }, Stamp::of(&meta)?));
        }
    }
}

/// A connection no shelf keeps: dropped with its ledger.
pub(super) fn alone(connection: Connection) -> Lease {
    // Nobody else holds this lock, so it is taken at once.
    Arc::new(Mutex::new(Opened::from(connection))).lock_arc()
}

/// The connections of one store.
struct Shelf {
    /// The store's path as it was opened.
    database: PathBuf,
    /// The file every connection here was opened on.
    file: FileId,
    /// The connections, leased and idle.
    slots: Vec<Slot>,
}

/// Sends one event on `faults` for each rollback of a connection to `database` refused.
fn report_refused(faults: &Faults, database: &Path, refusals: Vec<String>) {
    for refused in refusals {
        faults.emit(Fault::RollbackRefused {
            store: database.to_path_buf(),
            refused,
        });
    }
}

/// The shelves of one owner, at most [`STORES`], each of at most [`PER_STORE`]
/// connections. A clone is the same shelves. Only quick work runs under the lock; no
/// connection opens or closes there.
#[derive(Clone, Default)]
pub(crate) struct Shelves {
    /// Every shelf, keyed by the store's path.
    shelves: Arc<Mutex<Vec<Shelf>>>,
    /// Who opens a new connection.
    asker: Asker,
}

impl Shelves {
    /// The shelves of a running host, whose opens never wait long: a refused reload is tried again
    /// (larry#1085), and a drain waits for the runs that open the store (ADR 0269).
    pub(crate) fn of_host() -> Self {
        Self {
            shelves: Arc::default(),
            asker: Asker::Host,
        }
    }

    /// Who opens a new connection.
    pub(super) const fn asker(&self) -> Asker {
        self.asker
    }

    /// A connection to `database`, which is `file`: an idle one from its shelf, else the one
    /// `open` makes, shelved while there is room. Every idle connection a dropped ledger left
    /// in a transaction is rolled back first with `roll_back`, since its write lock would keep out every other
    /// writer; one whose rollback fails is taken off the shelf and reported on `faults`
    /// (larry#1053).
    ///
    /// # Errors
    ///
    /// The error of `open`.
    pub(super) fn lease(
        &self,
        database: &Path,
        file: FileId,
        faults: &Faults,
        open: impl FnOnce() -> Result<Connection, ExecError>,
        roll_back: impl Fn(&Connection) -> Result<(), rusqlite::Error>,
    ) -> Result<Lease, ExecError> {
        let (mut idle, mut retired, left) = self.checkout(database, file);
        retired.clear();
        // Sent once no lease is held: a channel that blocks never holds a write lock (larry#1053).
        let mut refusals = Vec::new();
        for (lease, slot) in left {
            match roll_back(&lease) {
                Ok(()) => {
                    if idle.is_none() {
                        idle = Some(lease);
                    }
                }
                Err(refused) => {
                    // Off the shelf before the lease ends, so no other caller meets it and
                    // reports it again.
                    self.evict(database, &slot);
                    drop(lease);
                    refusals.push(refused.to_string());
                }
            }
        }
        report_refused(faults, database, refusals);
        if let Some(lease) = idle {
            return Ok(lease);
        }
        let fresh: Slot = Arc::new(Mutex::new(Opened::from(open()?)));
        // Nobody else holds `fresh` yet, so this lock is taken at once.
        let lease = fresh.lock_arc();
        self.shelve(database, file, fresh);
        Ok(lease)
    }

    /// One look under the shelves lock: stale connections are taken off the shelf, the first
    /// idle connection on `file`'s shelf in autocommit is leased, and every idle one left in a
    /// transaction is leased too, for the caller to roll back outside the lock.
    fn checkout(&self, database: &Path, file: FileId) -> Checkout {
        let mut shelves = self.shelves.lock();
        let Some(shelf) = shelves.iter_mut().find(|shelf| shelf.database == database) else {
            return (None, Vec::new(), Vec::new());
        };
        let mut retired = Vec::new();
        if shelf.file != file {
            shelf.file = file;
            retired = std::mem::take(&mut shelf.slots);
        }
        let mut idle = None;
        let mut left = Vec::new();
        for slot in &shelf.slots {
            let Some(lease) = Mutex::try_lock_arc(slot) else {
                continue;
            };
            if !lease.is_autocommit() {
                left.push((lease, Arc::clone(slot)));
            } else if idle.is_none() {
                idle = Some(lease);
            }
        }
        (idle, retired, left)
    }

    /// Takes a rollback-failed `slot` off `database`'s shelf so no later caller sees it; the
    /// returned connection is closed outside the lock.
    fn evict(&self, database: &Path, slot: &Slot) -> Vec<Slot> {
        let mut shelves = self.shelves.lock();
        let Some(shelf) = shelves.iter_mut().find(|shelf| shelf.database == database) else {
            return Vec::new();
        };
        let Some(at) = shelf.slots.iter().position(|held| Arc::ptr_eq(held, slot)) else {
            return Vec::new();
        };
        vec![shelf.slots.swap_remove(at)]
    }

    /// Puts `fresh` on `database`'s shelf while it has room, making the shelf when the stores
    /// have room or one store has no connection leased, and returns what it took off for the
    /// caller to close outside the lock.
    fn shelve(&self, database: &Path, file: FileId, fresh: Slot) -> Vec<Slot> {
        let mut shelves = self.shelves.lock();
        if let Some(shelf) = shelves.iter_mut().find(|shelf| shelf.database == database) {
            let stale = if shelf.file == file {
                Vec::new()
            } else {
                shelf.file = file;
                std::mem::take(&mut shelf.slots)
            };
            if shelf.slots.len() < PER_STORE {
                shelf.slots.push(fresh);
            }
            return stale;
        }
        let mut evicted = Vec::new();
        if shelves.len() >= STORES {
            // Under the lock no lease can be taken, so a count of one is a slot nobody holds.
            let idle = shelves
                .iter()
                .position(|shelf| shelf.slots.iter().all(|slot| Arc::strong_count(slot) == 1));
            if let Some(at) = idle {
                evicted = shelves.swap_remove(at).slots;
            }
        }
        if shelves.len() < STORES {
            shelves.push(Shelf {
                database: database.to_path_buf(),
                file,
                slots: vec![fresh],
            });
        }
        evicted
    }

    /// The connections `database`'s shelf holds.
    #[cfg(test)]
    pub(crate) fn shelved(&self, database: &Path) -> usize {
        match self
            .shelves
            .lock()
            .iter()
            .find(|shelf| shelf.database == database)
        {
            Some(shelf) => shelf.slots.len(),
            None => 0,
        }
    }

    /// The stores that keep a shelf.
    #[cfg(test)]
    pub(crate) fn stores(&self) -> usize {
        self.shelves.lock().len()
    }
}
