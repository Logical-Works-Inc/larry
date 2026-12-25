//! Which file the write-ahead log belongs to (larry#1052, ADR 0269).
//!
//! `cp backup/executor.db state/` leaves the old log beside new bytes, and SQLite replays the
//! one over the other: a key the backup never held is admitted again. Size, times and salts
//! cannot tell that copy from a checkpoint, which also writes the file in place, so the
//! content does. Every change of the tenant keys draws a token, written in the same
//! transaction to page 1 (`application_id`) and to `key_epochs`; a checkpoint carries it into
//! the file, and the older tokens are let go. The file on disk then always names a token the
//! log knows, whatever is checkpointed and wherever a crash lands; a file that names another
//! one was put there by somebody else. That holds while the log has the page of
//! `key_epochs`: without it SQLite reads the tokens from the copy, and the copy vouches for
//! itself. So that page is written again at the start of each log.
//!
//! Sources: SQLite "How To Corrupt An SQLite Database File" (1.2, 1.3, 2.2), "Database File
//! Format" (1.3.13 application id), "Uniform Resource Identifiers" (`immutable`), CWE-672.

use std::fs::{File, Metadata, TryLockError};
use std::io::{self, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[cfg(windows)]
use lgwks_deps::storefront::rusqlite::FileControl;
use lgwks_deps::storefront::rusqlite::config::DbConfig;
use lgwks_deps::storefront::rusqlite::{
    self, Connection, ErrorCode, OptionalExtension as _, Transaction, TransactionBehavior,
};

use super::Ledger;
use super::pool::Opened;
use super::restore::{RestoreError, lock_file};
use crate::executor::ExecError;

/// The schema version whose step made `key_epochs`.
pub(super) const EPOCH_VERSION: u32 = 25;

/// Schema step 25: the tokens the store's file may name, the newest last. Row 1 is the
/// token 0 a file from before this step names.
pub(super) const EPOCH_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS key_epochs(\
    id INTEGER PRIMARY KEY, token INTEGER NOT NULL); \
    INSERT OR IGNORE INTO key_epochs(id, token) VALUES (1, 0);";

/// How long a change of the keys tries to reach the file. A reader that outlasts it, a
/// `sqlite3` shell left inside `BEGIN`, delays the guard and never the change.
const SETTLE_WITHIN: Duration = Duration::from_secs(1);

/// How long the first open of a store with no schema waits for the others making it. An emptied
/// store beside a live host looks the same, so this too stays under a supervisor's patience.
const CREATE_WITHIN: Duration = Duration::from_secs(5);

/// How long an open waits for the others that take their turn at the change to WAL: the minute each
/// later wait on the store has. A turn flushes, so a slow disk decides how long one lasts, and only
/// a process that hangs inside one lasts this long.
const TURN_WITHIN: Duration = Duration::from_secs(60);

/// How long an open asks for a store that another open was just refused, while it waited its turn.
const ASK_AGAIN: Duration = Duration::from_millis(100);

/// Who asks for a connection, which says how long it waits for its turn at the change to WAL.
#[derive(Debug, Clone, Copy, Default)]
pub(super) enum Asker {
    /// A command or a start: [`TURN_WITHIN`], since a refusal ends it.
    #[default]
    Command,
    /// A running host: the wait counts against the time for a program that holds the store. It asks
    /// again by itself, so a short wait is enough, and its drain opens the store too.
    Host,
}

/// The pause between two tries.
const SETTLE_PAUSE: Duration = Duration::from_millis(5);

/// The log past which a lease checkpoints: about the 1,000 pages SQLite waits for.
const LOG_LIMIT: u32 = 4 * 1024 * 1024;

/// What a write to the store's file moves: its length and its two times. The change time is
/// read because `cp -p` sets the other one back.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stamp {
    /// The bytes of the file.
    len: u64,
    /// The modification time.
    modified: SystemTime,
    /// The change time, in seconds and nanoseconds. Windows keeps one that the standard library
    /// does not read (rust-lang/rust#121478), and its `copy` keeps the other time.
    changed: Option<(i64, i64)>,
}

impl PartialEq for Stamp {
    /// Whether nothing wrote the file between the two. A stamp with no change time cannot say, so
    /// it equals none, itself included, and its file is judged again.
    fn eq(&self, other: &Self) -> bool {
        self.changed.is_some()
            && (self.len, self.modified, self.changed) == (other.len, other.modified, other.changed)
    }
}

impl Stamp {
    /// The stamp in `meta`.
    ///
    /// # Errors
    ///
    /// A system that keeps no modification time.
    pub(crate) fn of(meta: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt as _;
            Some((meta.ctime(), meta.ctime_nsec()))
        };
        #[cfg(not(unix))]
        let changed = None;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            changed,
        })
    }
}

/// One state of the tenant keys: its row in `key_epochs` and its token. The row number only
/// grows in one store, so a lower one is an older copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Epoch {
    /// The row number.
    pub(super) id: i64,
    /// The token the store's file names.
    pub(super) token: i64,
}

impl Epoch {
    /// Whether a store at `now` is another copy than the one at `self`, never a later state
    /// of it.
    pub(crate) fn left_by(self, now: Self) -> bool {
        now != self && now.id <= self.id
    }
}

/// Whether `refused` says another connection holds what was asked for.
fn is_busy(refused: &ExecError) -> bool {
    matches!(refused, ExecError::Sql(cause)
        if cause.sqlite_error_code() == Some(ErrorCode::DatabaseBusy))
}

/// Whether `cause` says the bytes are not a sound SQLite database.
pub(super) fn is_junk(cause: &rusqlite::Error) -> bool {
    matches!(
        cause.sqlite_error_code(),
        Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
    )
}

/// `database` as a URI that reads the file alone, past the log and every lock.
fn file_alone(database: &Path) -> String {
    let mut uri = String::from("file:");
    for &byte in database.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/._-".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push_str(&lgwks_std::hex::encode([byte]));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// The token `database`'s file names, `None` when its bytes are no database. SQLite reads it:
/// closing a descriptor of our own would drop every lock this process holds on the file.
fn token_on_disk(database: &Path) -> Result<Option<i64>, ExecError> {
    let database = std::fs::canonicalize(database).map_err(ExecError::KeyStore)?;
    let named = Connection::open_with_flags(
        file_alone(&database),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .and_then(|file| {
        // A checkpoint writes page 1 before the pages it counts, so a file caught in the
        // middle of one is shorter than it says; only page 1 is read here.
        file.execute_batch("PRAGMA writable_schema = ON")?;
        file.pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))
    });
    match named {
        Ok(token) => Ok(Some(token)),
        Err(ref cause) if is_junk(cause) => Ok(None),
        Err(cause) => Err(ExecError::Sql(cause)),
    }
}

/// Every epoch the store knows through its log, the newest last.
fn epochs(store: &Connection) -> Result<Vec<Epoch>, rusqlite::Error> {
    let mut statement = store.prepare("SELECT id, token FROM key_epochs ORDER BY id")?;
    let rows = statement.query_map([], |row| {
        Ok(Epoch {
            id: row.get(0)?,
            token: row.get(1)?,
        })
    })?;
    rows.collect()
}

/// How many epochs `store` knows: one once its keys are settled.
#[cfg(test)]
pub(super) fn known(store: &Connection) -> Result<usize, ExecError> {
    epochs(store).map(|rows| rows.len()).map_err(ExecError::Sql)
}

/// The schema version `store` reads.
pub(super) fn version(store: &Connection) -> Result<u32, ExecError> {
    store
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(ExecError::Sql)
}

/// The file `store` was opened on, links followed, so a link repointed since names no other.
fn file_of(store: &Connection) -> Result<PathBuf, ExecError> {
    store.path().map(PathBuf::from).ok_or_else(|| {
        ExecError::KeyStore(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the store has no path in UTF-8",
        ))
    })
}

/// The newest epoch of `store`, refused when the file under its log is not the one the log
/// was written over.
///
/// # Errors
///
/// [`ExecError::StoreOverwritten`], and the store's own errors.
pub(super) fn verify(store: &Connection) -> Result<Epoch, ExecError> {
    // Pages cached from the file before it was written over would answer for it.
    store
        .execute_batch("PRAGMA shrink_memory")
        .map_err(ExecError::Sql)?;
    let mut newest = Epoch::default();
    if version(store)? >= EPOCH_VERSION {
        let database = file_of(store)?;
        let overwritten = || ExecError::StoreOverwritten {
            store: database.clone(),
        };
        // A log that says the table is there, over a file without it, is another file's log.
        let read = || {
            epochs(store).map_err(|cause| {
                if is_junk(&cause) || cause.sqlite_error_code() == Some(ErrorCode::Unknown) {
                    overwritten()
                } else {
                    ExecError::Sql(cause)
                }
            })
        };
        let mut before = read()?;
        loop {
            let named = token_on_disk(&database)?;
            let after = read()?;
            let known = |rows: &[Epoch]| rows.iter().any(|row| Some(row.token) == named);
            if known(&before) || known(&after) {
                newest = after.last().copied().unwrap_or_default();
                break;
            }
            // Read again only when the keys changed between the reads: another writer moved on.
            if before == after {
                return Err(overwritten());
            }
            before = after;
        }
    }
    Ok(newest)
}

/// Says whether `store` leaves its log alone as it closes. Held is the rule: a checkpoint over a
/// copy writes the old keys into it and leaves nothing to refuse.
pub(super) fn hold_log(store: &Connection, held: bool) -> Result<(), ExecError> {
    store
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, held)
        .map(|_| ())
        .map_err(ExecError::Sql)
}

/// A connection to `database`, judged, with its newest epoch. It never checkpoints, and waits
/// `within` for whoever holds the file.
fn first_look(database: &Path, within: Duration) -> Result<(Connection, Epoch), ExecError> {
    let store = Connection::open(database).map_err(ExecError::Sql)?;
    store.busy_timeout(within).map_err(ExecError::Sql)?;
    hold_log(&store, true)?;
    let newest = verify(&store)?;
    Ok((store, newest))
}

/// The newest epoch of the store at `database`, which is only read.
///
/// # Errors
///
/// Those of [`verify`].
pub(crate) fn probe(database: &Path) -> Result<Epoch, ExecError> {
    #[cfg(windows)]
    own_files(database, false)?;
    first_look(database, SETTLE_WITHIN).map(|(_, newest)| newest)
}

/// What a write to the store at `database` moves: the stamp of its file and that of its log,
/// where a restore through SQLite lands (`sqlite3 executor.db ".restore backup.db"`).
///
/// # Errors
///
/// A file or a log that cannot be read.
pub(crate) fn stamps(database: &Path) -> io::Result<(Stamp, Option<Stamp>)> {
    let database = std::fs::canonicalize(database)?;
    let file = Stamp::of(&std::fs::metadata(&database)?)?;
    Ok((file, log_stamp(&database)?))
}

/// The log of `database`, which is the file itself: SQLite keeps the log beside the file a link
/// leads to, never beside the link.
fn log_of(database: &Path) -> PathBuf {
    let mut log = database.as_os_str().to_owned();
    log.push("-wal");
    PathBuf::from(log)
}

/// The next `N` four-byte fields of a log.
fn fields<const N: usize>(log: &mut impl Read) -> io::Result<[[u8; 4]; N]> {
    let mut read = [[0_u8; 4]; N];
    for field in &mut read {
        log.read_exact(field)?;
    }
    Ok(read)
}

/// Refuses a store that is not the person's alone, then makes what `SQLite` would make beside it,
/// the rollback journal with `journal`. Both come before `SQLite` opens `database`: it makes the
/// log at every open that finds none, in an elevated process as the Administrators group's.
#[cfg(windows)]
pub(super) fn own_files(database: &Path, journal: bool) -> Result<(), ExecError> {
    crate::private::store(database)
        .and_then(|()| crate::private::log_files(database, journal))
        .map_err(ExecError::KeyStore)
}

/// Has the last connection to close empty the log and keep it, as a file made anew by the next
/// open would not be the person's by itself.
#[cfg(windows)]
fn keep_log(store: &Connection) -> Result<(), ExecError> {
    store
        .file_control(Some(rusqlite::MAIN_DB), FileControl::PersistWal(&mut 1))
        .map_err(ExecError::Sql)
}

/// Whether the transactions in `log` hold every page of `wanted`. A frame counts while it has the salts of the
/// log's header: those after it are left from an earlier log.
fn commits_pages(mut log: impl Read + Seek, mut wanted: Vec<u32>) -> io::Result<bool> {
    let [_, _, page, _, one, two, _, _] = fields(&mut log)?;
    let page = i64::from(u32::from_be_bytes(page));
    loop {
        // A frame's fields: its page, the pages after a commit or 0, two salts, two checksums.
        let [number, commit, first, second, _, _] = fields(&mut log)?;
        if [first, second] != [one, two] {
            return Ok(false);
        }
        wanted.retain(|page| *page != u32::from_be_bytes(number));
        if wanted.is_empty() && commit != [0; 4] {
            return Ok(true);
        }
        log.seek_relative(page)?;
    }
}

/// [`commits_pages`] for the log beside `database`, which is the file itself; `false` with no log. SQLite locks no byte of a log, so closing this descriptor drops no lock.
fn log_holds(database: &Path, wanted: Vec<u32>) -> io::Result<bool> {
    match File::open(log_of(database)).and_then(|log| commits_pages(BufReader::new(log), wanted)) {
        Err(end)
            if matches!(
                end.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(false)
        }
        read => read,
    }
}

/// The page `store` keeps `key_epochs` on; a store from before that table has none.
fn epochs_page(store: &Connection) -> Result<Option<u32>, ExecError> {
    store
        .query_row(
            "SELECT rootpage FROM sqlite_master WHERE name = 'key_epochs'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(ExecError::Sql)
}

/// Takes the epochs from `from` to `newest` out and puts `newest` back, which writes its page to
/// the log. The page of a settled store comes out with the bytes it had, so a command that changes
/// nothing leaves the file as it was. An `UPDATE` to the same value would write no page.
fn rewrite(writing: &Connection, from: i64, newest: Epoch) -> Result<(), rusqlite::Error> {
    writing.execute(
        "DELETE FROM key_epochs WHERE id BETWEEN ?1 AND ?2",
        [from, newest.id],
    )?;
    writing
        .execute(
            "INSERT INTO key_epochs(id, token) VALUES (?1, ?2)",
            [newest.id, newest.token],
        )
        .map(|_| ())
}

/// The stamp of the log of `database`, which is the file itself, `None` when there is none.
fn log_stamp(database: &Path) -> io::Result<Option<Stamp>> {
    match std::fs::metadata(log_of(database)) {
        Ok(meta) => Stamp::of(&meta).map(Some),
        Err(none) if none.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(cause) => Err(cause),
    }
}

/// Whether the file of `store` is in WAL mode. The mode alone is what the connection remembers from
/// its last read, so the file is read first.
fn in_wal(store: &Connection) -> Result<bool, ExecError> {
    version(store)?;
    store
        .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))
        .map(|mode| mode.eq_ignore_ascii_case("wal"))
        .map_err(ExecError::Sql)
}

/// The lock file of the turns at the store `database`, which SQLite's own path of it names.
fn turn_of(database: &Path) -> PathBuf {
    let mut turn = database.as_os_str().to_owned();
    turn.push(".open-lock");
    PathBuf::from(turn)
}

/// The mark the last refused turn at `database` left, 0 for none. An open reads it before its first
/// look, which can already wait behind another open's turn.
pub(super) fn refusal_mark(database: &Path) -> u64 {
    std::fs::canonicalize(database)
        .and_then(|database| std::fs::metadata(turn_of(&database)))
        .map_or(0, |meta| meta.len())
}

/// Puts the store in WAL mode when it is not, waiting `within` at most for a program that
/// holds it. SQLite asks no busy handler at some steps of that change, so of several first opens
/// of a restored store some would be refused (larry#873). They take turns under the lock the
/// estate's own open takes for it, and only a host's wait for its turn counts against `within`.
///
/// A program that holds the store refuses the whole line together: a turn that ends so leaves the
/// lock file at another length, and an open that read `before`, its [`refusal_mark`], asks for
/// [`ASK_AGAIN`] only.
pub(super) fn take_wal(
    store: &Connection,
    within: Duration,
    asker: Asker,
    before: u64,
) -> Result<(), ExecError> {
    if in_wal(store)? {
        return Ok(());
    }
    let refused = |cause| ExecError::Restore(RestoreError::State(cause));
    let turn = lock_file(&turn_of(&file_of(store)?)).map_err(refused)?;
    let asked = Instant::now();
    let turn_within = match asker {
        Asker::Command => TURN_WITHIN,
        Asker::Host => within.saturating_sub(ASK_AGAIN),
    };
    while let Err(held) = turn.try_lock() {
        match held {
            TryLockError::WouldBlock if asked.elapsed() < turn_within => {
                std::thread::park_timeout(SETTLE_PAUSE);
            }
            TryLockError::WouldBlock => {
                return Err(refused(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "another process has been opening this store for {:.1} s; stop it and try \
                         again",
                        asked.elapsed().as_secs_f64()
                    ),
                )));
            }
            TryLockError::Error(cause) => return Err(refused(cause)),
        }
    }
    let seen = turn.metadata().map_err(refused)?.len();
    let patience = |most: Duration| {
        let most = if seen == before { most } else { ASK_AGAIN };
        let left = match asker {
            Asker::Command => most,
            Asker::Host => most.min(within.saturating_sub(asked.elapsed())),
        };
        store.busy_timeout(left).map_err(ExecError::Sql)
    };
    let changed = patience(CREATE_WITHIN)
        .and_then(|()| in_wal(store))
        .and_then(|done| {
            if done {
                return Ok(());
            }
            #[cfg(windows)]
            own_files(&file_of(store)?, true)?;
            patience(within)?;
            store
                .query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
                .map_err(ExecError::Sql)
        });
    if changed.as_ref().is_err_and(is_busy) {
        turn.set_len(seen.wrapping_add(1) % 4_096)
            .map_err(refused)?;
    }
    changed
}

/// The estate's open of `database`, judged first. A file in rollback mode, as many backups are,
/// changes mode only once no other connection holds it. The estate would wait a minute for that,
/// and the connections of a host the file was copied under never let go, so it waits
/// [`SETTLE_WITHIN`], or [`CREATE_WITHIN`] for a store with no schema yet.
/// The first look waits the longer time: until it has read the file, nothing says whether another
/// process is still making the store. The connection never
/// checkpoints by itself, not at a commit and not as it closes: only [`Opened::checkpoint`]
/// does, which judges the file first, since a lease may outlive the file it was judged by.
///
/// # Errors
///
/// Those of [`verify`] and of the open.
pub(super) fn open(database: &Path, asker: Asker) -> Result<Connection, ExecError> {
    #[cfg(windows)]
    own_files(database, false)?;
    let before = refusal_mark(database);
    let (first, _) = first_look(database, CREATE_WITHIN)?;
    let within = if version(&first)? > 0 {
        SETTLE_WITHIN
    } else {
        CREATE_WITHIN
    };
    take_wal(&first, within, asker, before)?;
    let store = lgwks_deps::sqlite::open(database).map_err(ExecError::Ledger)?;
    hold_log(&store, true)?;
    #[cfg(windows)]
    keep_log(&store)?;
    store
        .pragma_update(None, "wal_autocheckpoint", 0)
        .and_then(|()| store.pragma_update(None, "journal_size_limit", LOG_LIMIT))
        .map_err(ExecError::Sql)?;
    Ok(store)
}

/// Runs `work` on `store` with no patience for another connection's lock, then gives `store` back
/// the patience it had.
fn without_a_wait(
    store: &Connection,
    work: impl FnOnce() -> Result<(), ExecError>,
) -> Result<(), ExecError> {
    let waits: u32 = store
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .map_err(ExecError::Sql)?;
    let wait = |time| store.busy_timeout(time).map_err(ExecError::Sql);
    wait(Duration::ZERO)?;
    let done = work();
    wait(Duration::from_millis(u64::from(waits)))?;
    done
}

impl Opened {
    /// The newest epoch of the store, once its file is the one the log was written over. The log
    /// need not hold the epoch, but this connection remembers it.
    ///
    /// # Errors
    ///
    /// Those of [`verify`].
    pub(super) fn judge(&self) -> Result<Epoch, ExecError> {
        let now = verify(self)?;
        if self.judged.is_some_and(|(_, held)| held.left_by(now)) {
            return Err(ExecError::StoreOverwritten {
                store: file_of(self)?,
            });
        }
        Ok(now)
    }

    /// Runs a checkpoint of `kind` over a file judged just before; whether it was held back. The
    /// next write after a whole one starts a new log, so [`Opened::mark`] puts its pages in it at once.
    ///
    /// # Errors
    ///
    /// Those of [`Opened::judge`], with nothing written, and the store's own errors.
    pub(super) fn checkpoint(&self, kind: &str) -> Result<bool, ExecError> {
        self.judge()?;
        let held_back = self
            .query_row(&format!("PRAGMA wal_checkpoint({kind})"), [], |row| {
                let (busy, log, moved): (bool, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
                Ok(busy || moved < log)
            })
            .map_err(ExecError::Sql)?;
        if !held_back && epochs_page(self)?.is_some() {
            self.mark(true)?;
        }
        Ok(held_back)
    }

    /// Writes the newest epoch as it stands, which puts its page in the log, and with
    /// `first_page` the token too: page 1 also says the schema version, so a copy from before the
    /// epochs is told by it. That write moves the counter SQLite keeps there. It waits for no
    /// other writer: the next lease finds a log without the pages and tries again.
    ///
    /// # Errors
    ///
    /// Those of [`Opened::judge`], with nothing written, and the store's own errors.
    fn mark(&self, first_page: bool) -> Result<(), ExecError> {
        let marked = without_a_wait(self, || {
            let writing = Transaction::new_unchecked(self, TransactionBehavior::Immediate)
                .map_err(ExecError::Sql)?;
            let newest = self.judge()?;
            rewrite(&writing, newest.id, newest)
                .and_then(|()| {
                    if first_page {
                        writing.pragma_update(None, "application_id", newest.token)?;
                    }
                    writing.commit()
                })
                .map_err(ExecError::Sql)
        });
        match marked {
            Err(ref held) if is_busy(held) => Ok(()),
            done => done,
        }
    }

    /// Readies the log for this lease's writes: the pages of [`Opened::mark`] go into one that
    /// lacks them, and one past [`LOG_LIMIT`] that was written to since this connection last did it
    /// is checkpointed. A connection's first lease leaves page 1 alone: it may be all a command
    /// does that changes nothing, and the file must stay as it was.
    ///
    /// # Errors
    ///
    /// [`ExecError::StoreOverwritten`], and a log that cannot be read. Any other refusal
    /// is left to the next lease, as SQLite's own checkpoint leaves it to the next commit.
    pub(super) fn trim(&mut self) -> Result<(), ExecError> {
        let database = file_of(self)?;
        let log = log_stamp(&database).map_err(ExecError::KeyStore)?;
        let done = if log != self.trimmed && log.is_some_and(|log| log.len > u64::from(LOG_LIMIT)) {
            self.checkpoint("PASSIVE").and_then(|held_back| {
                if !held_back {
                    self.trimmed = log_stamp(&database).map_err(ExecError::KeyStore)?;
                }
                Ok(())
            })
        } else {
            let reused = self.hold.is_some();
            match epochs_page(self)? {
                None => Ok(()),
                Some(page) => {
                    let wanted = if reused { vec![1, page] } else { vec![page] };
                    if log_holds(&database, wanted).map_err(ExecError::KeyStore)? {
                        Ok(())
                    } else {
                        self.mark(reused)
                    }
                }
            }
        };
        match done {
            Err(refused @ ExecError::StoreOverwritten { .. }) => Err(refused),
            Ok(()) | Err(_) => Ok(()),
        }
    }
}

impl Drop for Opened {
    /// Lets the last connection fold the log as it closes, once the file is judged again.
    fn drop(&mut self) {
        if self.judge().is_ok() {
            // Refused, the log stays where it is, and the next open reads it.
            drop(hold_log(self, false));
        }
    }
}

/// The token after `last` for a change of the keys described by `change`: never 0, and drawn
/// from the content, so two copies that went different ways name different tokens.
fn next_token(last: i64, change: &str) -> i64 {
    let digest = lgwks_std::hash::blake3(format!("{last}:{change}").as_bytes());
    let head = digest
        .as_bytes()
        .first_chunk::<4>()
        .copied()
        .unwrap_or_default();
    // 31 bits: the header field is signed.
    i64::from(u32::from_be_bytes(head) & 0x7FFF_FFFF).max(1)
}

/// Every key `store` holds, as text.
fn every_key(store: &Connection) -> Result<String, rusqlite::Error> {
    let mut statement = store.prepare("SELECT tenant, digest FROM tenant_keys ORDER BY tenant")?;
    let mut rows = statement.query([])?;
    let mut all = String::new();
    while let Some(row) = rows.next()? {
        all.push_str(&row.get::<_, String>(0)?);
        all.push(':');
        all.push_str(&row.get::<_, String>(1)?);
        all.push('\n');
    }
    Ok(all)
}

impl Ledger {
    /// Runs `write`, a change of the tenant keys that `change` describes, under a new token,
    /// and carries both into the file. `false` when `write` touched no row.
    ///
    /// # Errors
    ///
    /// [`ExecError::StoreOverwritten`], and the store's own errors.
    pub(super) fn change_keys(
        &self,
        change: &str,
        write: impl FnOnce(&Connection) -> Result<usize, rusqlite::Error>,
    ) -> Result<bool, ExecError> {
        let changed = self.draw_epoch(change, write)?;
        if changed {
            self.settle_keys()?;
        }
        Ok(changed)
    }

    /// Commits `write` with the token of the keys it leaves.
    pub(super) fn draw_epoch(
        &self,
        change: &str,
        write: impl FnOnce(&Connection) -> Result<usize, rusqlite::Error>,
    ) -> Result<bool, ExecError> {
        let writing = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(ExecError::Sql)?;
        if write(&writing).map_err(ExecError::Sql)? == 0 {
            return Ok(false);
        }
        let last = epochs(&writing)
            .map_err(ExecError::Sql)?
            .last()
            .copied()
            .unwrap_or_default();
        let token = if last.token == 0 {
            // No token names the keys from before the epochs, so the first one hashes them all.
            next_token(0, &every_key(&writing).map_err(ExecError::Sql)?)
        } else {
            next_token(last.token, change)
        };
        writing
            .pragma_update(None, "application_id", token)
            .and_then(|()| writing.execute("INSERT INTO key_epochs(token) VALUES (?1)", [token]))
            .map_err(ExecError::Sql)?;
        writing.commit().map_err(ExecError::Sql)?;
        Ok(true)
    }

    /// Checkpoints until the file names the newest token, then lets the older ones go. It
    /// finishes what a process killed in [`Ledger::change_keys`] left, and gives the keys of a
    /// store from before `key_epochs` their first token. A store kept busy past
    /// [`SETTLE_WITHIN`] keeps its older tokens until the next call: the keys are stored either
    /// way, and a host must read them.
    ///
    /// # Errors
    ///
    /// [`ExecError::StoreOverwritten`], and the store's own errors.
    pub(crate) fn settle_keys(&self) -> Result<(), ExecError> {
        // One statement that waited its minute out would outlast every bound here.
        without_a_wait(&self.conn, || self.settle_soon())
    }

    /// Tries [`Ledger::settle_once`] until it is done or [`SETTLE_WITHIN`] is over.
    fn settle_soon(&self) -> Result<(), ExecError> {
        let asked = Instant::now();
        loop {
            match self.settle_once() {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(ref held) if is_busy(held) => {}
                Err(refused) => return Err(refused),
            }
            if asked.elapsed() >= SETTLE_WITHIN {
                return Ok(());
            }
            std::thread::park_timeout(SETTLE_PAUSE);
        }
    }

    /// One try, which waits for nobody: whether the file names the newest token and no other is
    /// left.
    fn settle_once(&self) -> Result<bool, ExecError> {
        if self.key_epoch()?.token == 0 && self.tenant_key_count()? > 0 {
            self.draw_epoch("", |_| Ok(1))?;
        }
        let known = epochs(&self.conn).map_err(ExecError::Sql)?;
        let Some(newest) = known.last().copied().filter(|_| known.len() > 1) else {
            return Ok(true);
        };
        // PASSIVE locks out no writer, and stops short of a page a reader still needs.
        self.conn.checkpoint("PASSIVE")?;
        if token_on_disk(&file_of(&self.conn)?)? != Some(newest.token) {
            return Ok(false);
        }
        let writing = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(ExecError::Sql)?;
        rewrite(&writing, 0, newest)
            .and_then(|()| writing.commit())
            .map_err(ExecError::Sql)?;
        Ok(true)
    }

    /// The newest epoch of the tenant keys.
    pub(crate) fn key_epoch(&self) -> Result<Epoch, ExecError> {
        Ok(epochs(&self.conn)
            .map_err(ExecError::Sql)?
            .last()
            .copied()
            .unwrap_or_default())
    }
}
