//! The answers retired runs keep, as rows of a SQLite database (larry#786,
//! ADR 0220).
//!
//! Each retirement is one batch, committed before the journal
//! file is renamed over. The file's keyed records hold the last batch and a
//! digest chain over every batch up to it, so the rename is the commit point: an
//! open drops the batches past that seal and refuses a database that no longer
//! derives it. A memory journal keeps its rows in a private temporary database
//! SQLite deletes when it is closed. What a retired run answers is on disk, so
//! memory holds no more than SQLite's page cache, however long the history.
//!
//! This module is the runtime's one user of `lgwks_deps` SQLite.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use lgwks_deps::storefront::rusqlite::{
    Connection, OptionalExtension as _, Row as Fetched, Statement, Transaction, TransactionBehavior,
};
use lgwks_std::hash;
use lgwks_std::json::serde::{Deserialize, Serialize};

use crate::runtime::error::RuntimeError;

/// A row naming the tenant and last state of a retired run.
pub(super) const RUN: i64 = 0;

/// A row naming the retired run a command identity belonged to.
pub(super) const COMMAND: i64 = 1;

/// A row naming an operation a retired run reserved.
pub(super) const OPERATION: i64 = 2;

/// One table for the three identities a retired run answers by, each row naming
/// its tenant. The key is the identity, because run, command and operation names
/// are each one namespace across tenants and another tenant is refused by name.
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS answers(kind INTEGER NOT NULL, id BLOB NOT NULL, \
    tenant BLOB NOT NULL, run BLOB NOT NULL, state BLOB NOT NULL, batch INTEGER NOT NULL, \
    PRIMARY KEY(kind, id)) WITHOUT ROWID; \
    CREATE INDEX IF NOT EXISTS answers_by_batch ON answers(batch, kind, id);";

/// A temporary database: a 2 MiB page cache, past which it writes to disk, and a
/// rollback journal in memory. It dies with the process, so a journal file for
/// it would create and delete one at every retirement for nothing.
const TEMPORARY: &str =
    "PRAGMA cache_size = -2048; PRAGMA journal_mode = MEMORY; PRAGMA synchronous = OFF;";

/// Writes one row of a batch.
const INSERT: &str = "INSERT INTO answers(kind, id, tenant, run, state, batch) \
    VALUES(?1, ?2, ?3, ?4, ?5, ?6)";

/// Every row up to a batch, in the order its digest is taken over.
const IN_ORDER: &str = "SELECT kind, id, tenant, run, state, batch FROM answers \
    WHERE batch <= ?1 ORDER BY batch, kind, id";

/// The one row of a kind and identity this journal reads.
const FIND: &str = "SELECT kind, id, tenant, run, state FROM answers \
    WHERE kind = ?1 AND id = ?2 AND batch <= ?3";

/// The rows of a batch a lost commit left behind, which the next batch
/// replaces.
const DELETE_PAST: &str = "DELETE FROM answers WHERE batch >= ?1";

/// Separates this digest chain from every other use of the hash.
const DOMAIN: &[u8] = b"larry.journal.retired.v1";

/// A device or engine refusal of the rows.
pub(super) fn refused(cause: impl std::error::Error + Send + Sync + 'static) -> RuntimeError {
    RuntimeError::RetiredStore {
        cause: Box::new(cause),
    }
}

/// The last batch a journal reads, and the digest chain up to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(in crate::runtime::journal) struct Seal {
    /// The last batch; zero before any retirement.
    batch: i64,
    /// The digest of every batch up to it.
    head: [u8; 32],
}

impl Seal {
    /// The seal once the batch `batch`, whose rows encode to `body`, follows.
    fn then(self, batch: i64, body: &[u8]) -> Self {
        let body = hash::blake3(body);
        let message = [DOMAIN, &self.head, &batch.to_le_bytes(), body.as_bytes()].concat();
        Self {
            batch,
            head: *hash::blake3(&message).as_bytes(),
        }
    }
}

/// One answer: the identity it is found by, whose it is, the run it belongs to
/// and, for a run, the state it ended in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Answer {
    /// [`RUN`], [`COMMAND`] or [`OPERATION`].
    pub(super) kind: i64,
    /// The identity looked up.
    pub(super) id: [u8; 16],
    /// The tenant the run belonged to.
    pub(super) tenant: [u8; 16],
    /// The retired run.
    pub(super) run: [u8; 16],
    /// The encoded last state of a [`RUN`] row, else empty.
    pub(super) state: Vec<u8>,
}

impl Answer {
    /// The row `fetched`, as its first five columns hold it.
    fn read(fetched: &Fetched<'_>) -> Result<Self, RuntimeError> {
        Ok(Self {
            kind: fetched.get(0).map_err(refused)?,
            id: fetched.get(1).map_err(refused)?,
            tenant: fetched.get(2).map_err(refused)?,
            run: fetched.get(3).map_err(refused)?,
            state: fetched.get(4).map_err(refused)?,
        })
    }

    /// Writes this answer as a row of `batch`.
    fn write(&self, insert: &mut Statement<'_>, batch: i64) -> Result<(), RuntimeError> {
        let row = (
            self.kind,
            self.id,
            self.tenant,
            self.run,
            &self.state,
            batch,
        );
        insert.execute(row).map_err(refused)?;
        Ok(())
    }

    /// Appends the bytes this row adds to its batch's digest.
    fn encode(&self, body: &mut Vec<u8>) {
        body.extend_from_slice(&self.kind.to_le_bytes());
        body.extend_from_slice(&self.id);
        body.extend_from_slice(&self.tenant);
        body.extend_from_slice(&self.run);
        body.extend_from_slice(&self.state.len().to_le_bytes());
        body.extend_from_slice(&self.state);
    }
}

/// One journal's view of the rows: the batches up to its seal.
#[derive(Debug)]
pub(super) struct Store {
    /// The database, shared with the clones of this journal.
    rows: Arc<Mutex<Connection>>,
    /// What this journal reads.
    seal: Seal,
    /// Whether this journal may add a batch; a clone may not.
    writer: bool,
}

impl Clone for Store {
    /// The same answers, read-only: a retirement of the clone copies them into a
    /// database of its own first, so the original keeps its one writer.
    fn clone(&self) -> Self {
        Self {
            rows: Arc::clone(&self.rows),
            seal: self.seal,
            writer: false,
        }
    }
}

impl Store {
    /// A writer over `rows`, which hold no batch.
    fn over(rows: Connection) -> Self {
        Self {
            rows: Arc::new(Mutex::new(rows)),
            seal: Seal::default(),
            writer: true,
        }
    }

    /// An empty database of its own, deleted by SQLite when it is closed.
    pub(super) fn temporary() -> Result<Self, RuntimeError> {
        // The empty name is SQLite's private on-disk temporary database.
        let rows = Connection::open("").map_err(refused)?;
        rows.execute_batch(TEMPORARY).map_err(refused)?;
        rows.execute_batch(SCHEMA).map_err(refused)?;
        Ok(Self::over(rows))
    }

    /// The database at `path`, created when absent.
    pub(super) fn at(path: &Path) -> Result<Self, RuntimeError> {
        // Before `SQLite` reads a file that is there, or makes one beside it (ADR 0274).
        #[cfg(windows)]
        crate::private::store(path).map_err(refused)?;
        crate::private::file(path).map_err(refused)?;
        #[cfg(windows)]
        crate::private::log_files(path, true).map_err(refused)?;
        let rows = lgwks_deps::sqlite::open(path).map_err(refused)?;
        lgwks_deps::sqlite::migrate(&rows, 1, &[SCHEMA]).map_err(refused)?;
        Ok(Self::over(rows))
    }

    /// The database at `path` as the journal file sealed it, or `None` when the
    /// file sealed nothing and there is none. A batch past the seal was written
    /// by a retirement whose file never took its place, so it is dropped: the
    /// file still holds those runs.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::RetiredUnproven`] when the file sealed answers the
    /// database does not hold, and [`RuntimeError::RetiredStore`] for a device
    /// or engine refusal.
    pub(super) fn reopen(path: &Path, seal: Seal) -> Result<Option<Self>, RuntimeError> {
        let unproven = RuntimeError::RetiredUnproven { batch: seal.batch };
        if !path.try_exists().map_err(refused)? {
            return if seal == Seal::default() {
                Ok(None)
            } else {
                Err(unproven)
            };
        }
        let mut store = Self::at(path)?;
        // Proven before anything is dropped: a refusal changes no row.
        if store.derive(seal.batch)? != seal {
            return Err(unproven);
        }
        store
            .lock()?
            .execute("DELETE FROM answers WHERE batch > ?1", [seal.batch])
            .map_err(refused)?;
        store.seal = seal;
        Ok(Some(store))
    }

    /// The connection. A holder that unwound refuses every later read, so a
    /// half-known database never answers "not retired".
    fn lock(&self) -> Result<MutexGuard<'_, Connection>, RuntimeError> {
        match self.rows.lock() {
            Ok(rows) => Ok(rows),
            Err(poisoned) => Err(refused(std::io::Error::other(poisoned.to_string()))),
        }
    }

    /// The seal the rows up to `batch` derive.
    fn derive(&self, batch: i64) -> Result<Seal, RuntimeError> {
        let rows = self.lock()?;
        let mut query = rows.prepare_cached(IN_ORDER).map_err(refused)?;
        let mut found = query.query([batch]).map_err(refused)?;
        let mut seal = Seal::default();
        let mut open: Option<i64> = None;
        let mut body = Vec::new();
        while let Some(fetched) = found.next().map_err(refused)? {
            let at: i64 = fetched.get(5).map_err(refused)?;
            if let Some(done) = open
                && done != at
            {
                seal = seal.then(done, &body);
                body.clear();
            }
            open = Some(at);
            Answer::read(fetched)?.encode(&mut body);
        }
        Ok(match open {
            Some(done) => seal.then(done, &body),
            None => seal,
        })
    }

    /// Whether this journal may add a batch.
    pub(super) const fn is_writer(&self) -> bool {
        self.writer
    }

    /// What the journal file seals.
    pub(super) const fn seal(&self) -> Seal {
        self.seal
    }

    /// Adds `answers` as the next batch. A batch an earlier
    /// call left behind, whose commit it was never told of, is replaced.
    pub(super) fn record(&mut self, mut answers: Vec<Answer>) -> Result<(), RuntimeError> {
        answers.sort_unstable();
        answers.dedup_by_key(|answer| (answer.kind, answer.id));
        let batch = self.seal.batch.saturating_add(1);
        let mut body = Vec::new();
        {
            let rows = self.lock()?;
            let change = Transaction::new_unchecked(&rows, TransactionBehavior::Immediate)
                .map_err(refused)?;
            {
                let mut delete = change.prepare_cached(DELETE_PAST).map_err(refused)?;
                delete.execute([batch]).map_err(refused)?;
            }
            {
                let mut insert = change.prepare_cached(INSERT).map_err(refused)?;
                for answer in &answers {
                    answer.write(&mut insert, batch)?;
                    answer.encode(&mut body);
                }
            }
            change.commit().map_err(refused)?;
        }
        self.seal = self.seal.then(batch, &body);
        Ok(())
    }

    /// A writer holding a copy of the answers this journal reads, in a temporary
    /// database of its own.
    pub(super) fn fork(&self) -> Result<Self, RuntimeError> {
        let mut copy = Self::temporary()?;
        {
            let rows = self.lock()?;
            let target = copy.lock()?;
            let change = Transaction::new_unchecked(&target, TransactionBehavior::Immediate)
                .map_err(refused)?;
            {
                let mut query = rows.prepare_cached(IN_ORDER).map_err(refused)?;
                let mut found = query.query([self.seal.batch]).map_err(refused)?;
                let mut insert = change.prepare_cached(INSERT).map_err(refused)?;
                while let Some(fetched) = found.next().map_err(refused)? {
                    let batch: i64 = fetched.get(5).map_err(refused)?;
                    Answer::read(fetched)?.write(&mut insert, batch)?;
                }
            }
            change.commit().map_err(refused)?;
        }
        copy.seal = self.seal;
        Ok(copy)
    }

    /// The answer found by `id` among rows of `kind`. The connection parses
    /// the lookup once and keeps it (larry#909).
    pub(super) fn find(&self, kind: i64, id: [u8; 16]) -> Result<Option<Answer>, RuntimeError> {
        let rows = self.lock()?;
        let mut query = rows.prepare_cached(FIND).map_err(refused)?;
        query
            .query_row((kind, id, self.seal.batch), |fetched| {
                Ok(Answer::read(fetched))
            })
            .optional()
            .map_err(refused)?
            .transpose()
    }

    /// How many times the connection's one parsed lookup ran, as SQLite counts
    /// it (`SQLITE_STMTSTATUS_RUN`).
    #[cfg(test)]
    pub(super) fn lookups_run(&self) -> Result<i32, RuntimeError> {
        let rows = self.lock()?;
        let query = rows.prepare_cached(FIND).map_err(refused)?;
        Ok(query.get_status(lgwks_deps::storefront::rusqlite::StatementStatus::Run))
    }
}

/// Windows: rows that others may open, or a log beside them that others may, are refused before
/// `SQLite` reads either, and nothing is made beside them (larry#1068, CWE-732).
#[cfg(all(test, windows))]
#[test]
fn rows_that_are_not_the_persons_are_refused_unread() -> Result<(), Box<dyn std::error::Error>> {
    use crate::executor::sim_tree::{leftover, scratch};

    for wide in ["", "-wal"] {
        let beside = scratch("retired-not-ours")?;
        let rows = beside.join("run.journal.retired");
        if !wide.is_empty() {
            crate::private::put(&rows, b"")?;
        }
        // A file renamed in keeps the list it had in the folder it was made in.
        let open = leftover("larry-retired-wide", "held")?;
        let bad = beside.join(format!("run.journal.retired{wide}"));
        std::fs::rename(open.join("held"), &bad)?;
        let names = || -> std::io::Result<usize> { Ok(std::fs::read_dir(&*beside)?.count()) };
        let before = names()?;
        let refused = Store::reopen(&rows, Seal::default()).map(drop);
        let said = refused.err().map(|cause| cause.to_string());
        assert!(
            said.as_ref()
                .is_some_and(|text| text.contains("LARRY_STATE_DIR")),
            "{wide}: {said:?}"
        );
        assert_eq!(names()?, before, "{wide}: something was made");
        assert_eq!(std::fs::read(&bad)?, b"left by a dead run", "{wide}");
    }
    Ok(())
}
