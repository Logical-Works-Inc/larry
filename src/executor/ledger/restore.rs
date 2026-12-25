//! `larry restore <backup>` (larry#1052, ADR 0269): the one supported way to put a copy of
//! `executor.db` back.
//!
//! The backup is copied beside the store, judged there and folded into one file with no log.
//! Then the store's own log is folded or, when the store is what `epochs` refuses, removed, and
//! the copy is renamed over the store. A crash leaves the old store or the new one, never one
//! file under the other's log. Every open store holds the lock below shared and `larry serve`
//! holds it for its life, so a restore never runs beside a host still admitting the old keys.
//!
//! Sources: POSIX `rename(2)`, `flock(2)`, SQLite "How To Corrupt An SQLite Database File" (1.3,
//! 1.4), CWE-367.

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_macros::Error;

use super::{epochs, private_tree};
use crate::executor::{ExecError, state_dir};
use crate::private;

/// The lock file beside the store.
const LOCK: &str = "executor.db.lock";

/// The empty file that says who runs a restore.
#[cfg(unix)]
const PROBE: &str = "executor.db.owner";

/// The copy a restore judges before it takes the store's name.
const STAGED: &str = "executor.db.restore";

/// The store a restore replaced, kept until the next one.
const REPLACED: &str = "executor.db.replaced";

/// What SQLite keeps beside a database, by suffix.
const BESIDE: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Why a restore changed nothing.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RestoreError {
    /// A host or a session has the store open.
    #[error(
        "a larry process is using this state directory; stop `larry serve` and every session, \
         then run it again"
    )]
    InUse,
    /// The backup could not be read, or is no regular file.
    #[error("cannot read the backup {}: {cause}", path.display())]
    Backup {
        /// The path given.
        path: PathBuf,
        /// The refusal.
        #[source]
        cause: io::Error,
    },
    /// The backup is not a sound store this build reads.
    #[error("the backup is not a larry store: {why}")]
    NotAStore {
        /// What was wrong with it.
        why: String,
    },
    /// The state directory refused the lock, the copy or the rename.
    #[error("the state directory refused: {0}")]
    State(#[source] io::Error),
}

/// `path` with `suffix` after its file name.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Removes `path`; one that is not there is removed already.
fn remove(path: &Path) -> io::Result<()> {
    match private::past_deletion(path, || std::fs::remove_file(path)) {
        Err(gone) if gone.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// Removes what SQLite keeps beside `database`.
fn remove_beside(database: &Path) -> io::Result<()> {
    BESIDE
        .iter()
        .try_for_each(|suffix| remove(&beside(database, suffix)))
}

/// The lock file at `lock`, open and not yet locked. One made here belongs to the owner of the
/// directory it is in: a command run once as root must not leave a lock the service cannot open.
/// Only the new file is given away, by its descriptor, and a new file follows no link (CWE-59).
pub(super) fn lock_file(lock: &Path) -> io::Result<File> {
    let named =
        |cause: io::Error| io::Error::new(cause.kind(), format!("{}: {cause}", lock.display()));
    let there = || File::options().read(true).write(true).open(lock);
    match there() {
        Err(none) if none.kind() == io::ErrorKind::NotFound => {}
        opened => return opened.map_err(named),
    }
    match private::new_file(lock) {
        // Another process made it in between.
        Err(raced) if raced.kind() == io::ErrorKind::AlreadyExists => there().map_err(named),
        made => {
            let made = made.map_err(named)?;
            #[cfg(unix)]
            give_to_owner(&made, lock).map_err(named)?;
            Ok(made)
        }
    }
}

/// Gives the new file `made` at `lock` to the owner of the directory it is in. Windows needs no
/// such step: a new file there is the person's, elevated or not.
#[cfg(unix)]
fn give_to_owner(made: &File, lock: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, fchown};

    let Some(owner) = lock.parent().map(std::fs::metadata).transpose()? else {
        return Ok(());
    };
    if made.metadata()?.uid() == owner.uid() {
        return Ok(());
    }
    match fchown(made, Some(owner.uid()), Some(owner.gid())) {
        // A container's root may not give files away; the lock is then its own, as its store is.
        Err(kept)
            if matches!(
                kept.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidInput
            ) =>
        {
            Ok(())
        }
        given => given,
    }
}

/// Refuses the user who made `made` when `state`'s store is another's. The store's owner decides,
/// since a container's root keeps its store in a directory of the host's user. With no store, or a
/// link to one, which an admin may have made, the directory's owner does.
#[cfg(unix)]
fn made_by_owner(made: &File, state: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;

    let database = state.join("executor.db");
    let (owned, meta) = match std::fs::symlink_metadata(&database) {
        Ok(store) if !store.is_symlink() => (database, store),
        Err(cause) if cause.kind() != io::ErrorKind::NotFound => return Err(cause),
        _ => (state.to_path_buf(), std::fs::metadata(state)?),
    };
    let (caller, owner) = (made.metadata()?.uid(), meta.uid());
    if caller == owner {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "{} belongs to user {owner} and this is user {caller}; run the restore as user {owner}",
            owned.display()
        ),
    ))
}

/// Refuses a caller who does not own the store in `state`, root included. The store would be left
/// to the caller and lock the service out, so this runs before any other name in `state` is
/// opened. A new file says who the caller is, and `create_new` follows no link.
#[cfg(unix)]
fn own_store(state: &Path) -> io::Result<()> {
    let probe = state.join(PROBE);
    remove(&probe)?;
    let made = File::create_new(&probe)?;
    let owned = made_by_owner(&made, state);
    remove(&probe)?;
    owned
}

/// The file `backup` leads to, links followed, since SQLite keeps a log beside the file and not
/// beside a link. A file the restore removes before it copies is refused.
fn backup_file(backup: &Path, staged: &Path) -> io::Result<PathBuf> {
    let file = std::fs::canonicalize(backup)?;
    let cleared = BESIDE.iter().map(|suffix| beside(staged, suffix));
    for path in cleared.chain([staged.to_path_buf()]) {
        if std::fs::canonicalize(path).is_ok_and(|path| path == file) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "every restore clears a file of this name; move it out of the state directory first",
            ));
        }
    }
    Ok(file)
}

/// The lock file of the store in `state`, open and not yet locked. With no lock file no larry has
/// the store open, so on Windows a store that is not the person's is refused before one is made.
fn store_lock(state: &Path) -> Result<File, ExecError> {
    let lock = state.join(LOCK);
    #[cfg(windows)]
    if !lock.exists() {
        private::store(&state.join("executor.db")).map_err(ExecError::KeyStore)?;
    }
    lock_file(&lock).map_err(|cause| ExecError::Restore(RestoreError::State(cause)))
}

/// The store's lock, shared, in a state directory made when missing: held while a store is
/// open, and by a host for its life. It waits for a restore under way.
///
/// # Errors
///
/// [`ExecError::StateDir`] when the state directory cannot be made, and
/// [`ExecError::Restore`] when the lock file cannot be made or locked.
pub(crate) fn hold_store(state: &Path) -> Result<File, ExecError> {
    let refused = |cause| ExecError::Restore(RestoreError::State(cause));
    private_tree(state, &[]).map_err(ExecError::StateDir)?;
    let held = store_lock(state)?;
    held.lock_shared().map_err(refused)?;
    Ok(held)
}

/// Copies the regular file `from` to `to`, a new owner-only file. One that is being deleted is not
/// waited for: a program is in the middle of a commit then, and the database copied before may be
/// torn without the journal that goes.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    if !std::fs::metadata(from)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut read = File::open(from)?;
    io::copy(&mut read, &mut private::new_file(to)?)?;
    Ok(())
}

/// Folds `store`'s log into its file and leaves nothing beside it.
fn fold(store: &Connection) -> Result<(), ExecError> {
    let mode: String = store
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .map_err(ExecError::Sql)?;
    if mode.eq_ignore_ascii_case("delete") {
        Ok(())
    } else {
        Err(ExecError::Restore(RestoreError::InUse))
    }
}

/// Judges the copy at `staged`, past reading as a database: a store of a version this build
/// knows, every page sound, its log its own. It ends as one file.
fn judge(staged: &Path) -> Result<(), ExecError> {
    let not = |why: String| ExecError::Restore(RestoreError::NotAStore { why });
    #[cfg(windows)]
    epochs::own_files(staged, true)?;
    let store = Connection::open(staged).map_err(ExecError::Sql)?;
    epochs::hold_log(&store, true)?;
    epochs::verify(&store)?;
    let version = epochs::version(&store)?;
    if !(1..=epochs::EPOCH_VERSION).contains(&version) {
        return Err(not(format!(
            "its schema version is {version}, and this larry reads 1 to {}",
            epochs::EPOCH_VERSION
        )));
    }
    let ours: bool = store
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'live_groups')",
            [],
            |row| row.get(0),
        )
        .map_err(ExecError::Sql)?;
    if !ours {
        return Err(not(String::from("it holds another program's tables")));
    }
    let sound: String = store
        .query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))
        .map_err(ExecError::Sql)?;
    if sound != "ok" {
        return Err(not(sound));
    }
    fold(&store)
}

/// The refusal of the backup at `path`.
fn unread(path: &Path, cause: io::Error) -> ExecError {
    ExecError::Restore(RestoreError::Backup {
        path: path.to_path_buf(),
        cause,
    })
}

/// Copies `backup`, with the log and the rollback journal beside it when it has them, to `staged`
/// and judges it there. Without its journal a file a killed program was writing holds rows of a
/// transaction that never committed, and `integrity_check` can pass it (larry#1083).
fn stage(backup: &Path, staged: &Path) -> Result<(), ExecError> {
    copy_new(backup, staged).map_err(|cause| unread(backup, cause))?;
    for suffix in ["-wal", "-journal"] {
        let from = beside(backup, suffix);
        match copy_new(&from, &beside(staged, suffix)) {
            Err(none) if none.kind() == io::ErrorKind::NotFound => {}
            copied => copied.map_err(|cause| unread(&from, cause))?,
        }
    }
    judge(staged).map_err(|refused| {
        if matches!(refused, ExecError::Restore(_)) {
            return refused;
        }
        let why = if matches!(refused, ExecError::StoreOverwritten { .. }) {
            String::from("the log beside it is another file's")
        } else {
            refused.to_string()
        };
        ExecError::Restore(RestoreError::NotAStore { why })
    })?;
    // Windows syncs only a handle that may write.
    File::options()
        .write(true)
        .open(staged)
        .and_then(|file| file.sync_all())
        .map_err(|cause| ExecError::Restore(RestoreError::State(cause)))
}

/// Leaves the store at `database` as one file with no log. The log of a store that is junk or
/// was written over is dropped: it belongs to no file here.
fn settle(database: &Path) -> Result<(), ExecError> {
    if database.exists() {
        #[cfg(windows)]
        epochs::own_files(database, true)?;
        let folded = Connection::open(database)
            .map_err(ExecError::Sql)
            .and_then(|store| {
                epochs::hold_log(&store, true)?;
                epochs::verify(&store)?;
                fold(&store)
            });
        match folded {
            Ok(()) | Err(ExecError::StoreOverwritten { .. }) => {}
            Err(ExecError::Sql(ref cause)) if epochs::is_junk(cause) => {}
            Err(refused) => return Err(refused),
        }
    }
    remove_beside(database).map_err(|cause| ExecError::Restore(RestoreError::State(cause)))
}

/// Names the store at `database` `replaced` as well. A link is made again, not linked to: Linux
/// refuses a hard link to a file of another user, and an admin may have made this one.
fn keep(database: &Path, replaced: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if database.is_symlink() {
        return std::os::unix::fs::symlink(std::fs::read_link(database)?, replaced);
    }
    match std::fs::hard_link(database, replaced) {
        Err(none) if none.kind() == io::ErrorKind::NotFound => Ok(()),
        linked => linked,
    }
}

/// Renames `staged` over the store, keeping the store it replaces as [`REPLACED`].
fn swap(state: &Path, staged: &Path, database: &Path) -> io::Result<()> {
    let replaced = state.join(REPLACED);
    remove(&replaced)?;
    keep(database, &replaced)?;
    std::fs::rename(staged, database)?;
    crate::sync_directory(state)
}

/// Puts `backup` in the place of the store in `read`'s state directory and returns the store's
/// path. A key the backup does not hold is admitted by no host from here on.
///
/// # Errors
///
/// [`ExecError::StateDirUnset`], and [`ExecError::Restore`] with the store as it was.
pub fn restore_store(
    read: impl Fn(&str) -> Option<String>,
    backup: &Path,
) -> Result<PathBuf, ExecError> {
    let refused = |cause| ExecError::Restore(RestoreError::State(cause));
    let state = private_tree(&state_dir(&read)?, &[]).map_err(ExecError::StateDir)?;
    // On Windows a store that is not the person's alone is refused as it is opened. The refusal
    // says how a new state directory takes its rows.
    #[cfg(unix)]
    own_store(&state).map_err(refused)?;
    let alone = store_lock(&state)?;
    alone.try_lock().map_err(|held| match held {
        TryLockError::WouldBlock => ExecError::Restore(RestoreError::InUse),
        TryLockError::Error(cause) => refused(cause),
    })?;
    let (staged, database) = (state.join(STAGED), state.join("executor.db"));
    let file = backup_file(backup, &staged).map_err(|cause| unread(backup, cause))?;
    // What a killed restore left.
    let clear = || remove(&staged).and_then(|()| remove_beside(&staged));
    clear().map_err(refused)?;
    let done = stage(&file, &staged)
        .and_then(|()| settle(&database))
        .and_then(|()| swap(&state, &staged, &database).map_err(refused));
    match (done, clear()) {
        (Ok(()), Ok(())) => Ok(database),
        (Ok(()), Err(cause)) => Err(refused(cause)),
        (Err(cause), Ok(())) => Err(cause),
        (Err(cause), Err(fault)) => Err(ExecError::cleanup(
            cause,
            "removing the copy of the backup",
            refused(fault),
        )),
    }
}

/// Seeded simulations of the restore and of the copies it replaces.
#[cfg(test)]
#[path = "../sim_restore.rs"]
mod sim;
