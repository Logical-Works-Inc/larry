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
//! and its old connections are never served (CWE-672).

use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use lgwks_deps::storefront::rusqlite::Connection;
use parking_lot::{ArcMutexGuard, Mutex, RawMutex};

use crate::executor::ExecError;

/// Connections one store keeps, leased and idle: `larry serve` runs 32 hosts at once, each
/// holding a ledger at a time.
pub(super) const PER_STORE: usize = 32;

/// Stores that keep a shelf: the tenant state directories one owner serves at once.
pub(super) const STORES: usize = 16;

/// A leased connection; dropping it hands the connection back.
pub(super) type Lease = ArcMutexGuard<RawMutex, Connection>;

/// One connection on a shelf.
type Slot = Arc<Mutex<Connection>>;

/// Which file a connection was opened on: the device, the inode and, where the file system
/// keeps it, the birth time, so a store made again on a reused inode is a different file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileId {
    /// The device holding the file.
    device: u64,
    /// The inode number.
    inode: u64,
    /// The birth time; a file system without one leaves it out.
    born: Option<SystemTime>,
}

impl FileId {
    /// The identity of the open `file`.
    ///
    /// # Errors
    ///
    /// [`ExecError::KeyStore`] when its metadata cannot be read.
    #[cfg(unix)]
    pub(super) fn of(file: &std::fs::File) -> Result<FileId, ExecError> {
        let meta = file.metadata().map_err(ExecError::KeyStore)?;
        // A file system with no birth time leaves the device and inode to decide alone.
        let born = match meta.created() {
            Ok(at) => Some(at),
            Err(missing) if missing.kind() == io::ErrorKind::Unsupported => None,
            Err(error) => return Err(ExecError::KeyStore(error)),
        };
        Ok(FileId {
            device: meta.dev(),
            inode: meta.ino(),
            born,
        })
    }

    /// A system with no device and inode keeps no store, as it keeps no state tree.
    #[cfg(not(unix))]
    pub(super) fn of(_file: &std::fs::File) -> Result<FileId, ExecError> {
        Err(ExecError::KeyStore(io::Error::new(
            io::ErrorKind::Unsupported,
            "no file identity here",
        )))
    }
}

/// A connection no shelf keeps: dropped with its ledger.
pub(super) fn alone(connection: Connection) -> Lease {
    // Nobody else holds this lock, so it is taken at once.
    Arc::new(Mutex::new(connection)).lock_arc()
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

/// The shelves of one owner, at most [`STORES`], each of at most [`PER_STORE`]
/// connections. A clone is the same shelves. Only quick work runs under the lock; no
/// connection opens or closes there.
#[derive(Clone, Default)]
pub(crate) struct Shelves {
    /// Every shelf, keyed by the store's path.
    shelves: Arc<Mutex<Vec<Shelf>>>,
}

impl Shelves {
    /// A connection to `database`, which is `file`: an idle one from its shelf, with any
    /// transaction a dropped ledger left open rolled back, else the one `open` makes,
    /// shelved while there is room.
    ///
    /// # Errors
    ///
    /// The error of `open`, or [`ExecError::Sql`] when a left transaction cannot be rolled
    /// back.
    pub(super) fn lease(
        &self,
        database: &Path,
        file: FileId,
        open: impl FnOnce() -> Result<Connection, ExecError>,
    ) -> Result<Lease, ExecError> {
        // Each statement that takes connections off a shelf discards them after its lock is
        // released, so a connection never closes under the lock.
        self.unshelve_stale(database, file);
        if let Some(lease) = self.take_idle(database, file) {
            if !lease.is_autocommit() {
                lease.execute_batch("ROLLBACK").map_err(ExecError::Sql)?;
            }
            return Ok(lease);
        }
        let fresh: Slot = Arc::new(Mutex::new(open()?));
        // Nobody else holds `fresh` yet, so this lock is taken at once.
        let lease = fresh.lock_arc();
        self.shelve(database, file, fresh);
        Ok(lease)
    }

    /// The connections on `database`'s shelf when they were opened on a file that is no
    /// longer `file`, taken off it; the shelf is `file`'s from now.
    fn unshelve_stale(&self, database: &Path, file: FileId) -> Vec<Slot> {
        let mut shelves = self.shelves.lock();
        if let Some(shelf) = shelves.iter_mut().find(|shelf| shelf.database == database)
            && shelf.file != file
        {
            shelf.file = file;
            return std::mem::take(&mut shelf.slots);
        }
        Vec::new()
    }

    /// An idle connection on `database`'s shelf while the shelf is `file`'s: a slot that will
    /// not lock is leased, and the next one is tried.
    fn take_idle(&self, database: &Path, file: FileId) -> Option<Lease> {
        let shelves = self.shelves.lock();
        let shelf = shelves
            .iter()
            .find(|shelf| shelf.database == database && shelf.file == file)?;
        shelf.slots.iter().find_map(Mutex::try_lock_arc)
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
