//! Files and directories only their owner can open (larry#782, larry#1068, ADR 0274, CWE-732). The
//! state directory, the store, the journal key and a retired run's rows are made here, on every
//! system, with their protection in the call that makes them.
//!
//! On Unix that is a mode, and what was left wider is narrowed. On Windows it is an access list
//! that names the user and the system (`lgwks_std::fs::private`), read back through a handle: what
//! is not shown to be the user's alone is refused, since Larry cannot say who already read it. The
//! list and the owner name the person, not the shell, so an elevated shell and a normal one open
//! the same store. What an elevated process makes with no owner named is the Administrators
//! group's, and both shells refuse that alike. So the files `SQLite` keeps beside a store are made
//! here before it looks for them ([`log_files`]).

use std::fs::File;
use std::io;
use std::path::Path;
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

/// Makes `path` and any missing parent, each open to its owner alone. A directory already there
/// is left as it is.
#[cfg(test)]
pub(crate) fn make_tree(path: &Path) -> io::Result<()> {
    platform::make_tree(path)
}

/// [`make_tree`] for the directory a journal key file is in: a refusal says so.
pub(crate) fn key_tree(path: &Path) -> io::Result<()> {
    platform::key_tree(path)
}

/// Makes `path` as [`make_tree`] does, and leaves it open to its owner alone when it was there:
/// narrowed on Unix, refused on Windows.
pub(crate) fn directory(path: &Path) -> io::Result<()> {
    platform::directory(path)
}

/// A new file at `path` only its owner opens; a name that is taken, by a link too, is
/// [`io::ErrorKind::AlreadyExists`].
pub(crate) fn new_file(path: &Path) -> io::Result<File> {
    platform::new_file(path)
}

/// [`new_file`] for a file beside the journal key: a refusal says so.
pub(crate) fn new_key_file(path: &Path) -> io::Result<File> {
    platform::new_key_file(path)
}

/// Makes the file `path` when there is none. One that is there is not opened: on Unix closing the
/// descriptor would drop the locks this process's connections hold on a database.
pub(crate) fn file(path: &Path) -> io::Result<()> {
    if past_deletion(path, || path.try_exists())? {
        return Ok(());
    }
    platform::file(path)
}

/// Leaves the file `path` of a state directory open to its owner alone: narrowed on Unix, refused
/// on Windows. A file that is not there is left so.
pub(crate) fn narrowed(path: &Path) -> io::Result<()> {
    match platform::narrowed(path) {
        Err(gone) if gone.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// Does `act` on the file `path`, and on Windows again while the file there is being deleted: its
/// name is not free yet, and an open is refused as one of a file closed to the person is (larry#1093).
pub(crate) fn past_deletion<T>(path: &Path, act: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    platform::past_deletion(path, act)
}

/// `ERROR_ACCESS_DENIED`: a file closed to the person, or one that is being deleted.
#[cfg(any(windows, test))]
const ACCESS_DENIED: i32 = 5;

/// The pause between two tries.
#[cfg(any(windows, test))]
const GOING_PAUSE: Duration = Duration::from_millis(5);

/// How many refusals in a row show a file that stays to be closed, or a free name to be one that may
/// not be taken, as in a folder nobody may write to. One alone may be of the file before: a name is
/// free, and another start makes a new file, between the refusal and the question.
#[cfg(any(windows, test))]
const CLOSED_AFTER: u32 = 3;

/// What holds a name that was refused.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    /// A file that is being deleted.
    Going,
    /// Nothing, or nothing any more.
    Free,
    /// A file that stays, or nobody can say.
    Kept,
}

/// Does `act` again for at most `within` while `named` says that the file it is refused is going.
/// Only `act` lets a file pass: `named` says whether to ask it again, and which refusal to tell.
/// The answer for a file that did not go is [`io::ErrorKind::ResourceBusy`]; every other refusal is
/// told as `act` gave it.
#[cfg(any(windows, test))]
fn tried<T>(
    within: Duration,
    mut act: impl FnMut() -> io::Result<T>,
    mut named: impl FnMut() -> Named,
) -> io::Result<T> {
    let asked = Instant::now();
    let mut last = Named::Going;
    let mut alike = 0_u32;
    loop {
        let denied = match act() {
            Err(cause) if cause.raw_os_error() == Some(ACCESS_DENIED) => cause,
            done => return done,
        };
        let late = asked.elapsed() >= within;
        let now = named();
        alike = if now == last {
            alike.saturating_add(1)
        } else {
            1
        };
        last = now;
        if now == Named::Going {
            if late {
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    "is being deleted and a program still has it open. Close that program, then \
                     try again",
                ));
            }
        } else if late || alike >= CLOSED_AFTER {
            return Err(denied);
        }
        std::thread::park_timeout(GOING_PAUSE);
    }
}

/// Refuses the open file at `path` unless it is shown to be its owner's alone.
#[cfg(windows)]
pub(crate) use windows::check;

/// Windows: refuses the database at the path, and each file `SQLite` left beside it, unless it is
/// shown to be the user's alone. It comes before `SQLite` opens any of them: an open reads the log
/// into the store.
#[cfg(windows)]
pub(crate) use windows::store;

/// Windows: makes the files `SQLite` would make beside a database, so they are the person's own.
/// `SQLite` takes an empty one for none (`sqlite3OsAccess`), so what it reads stays the same.
#[cfg(windows)]
pub(crate) use windows::log_files;

/// The mode bits.
#[cfg(unix)]
mod unix {
    use std::fs::{DirBuilder, File, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
    use std::path::Path;

    /// The owner-only mode of a file.
    const FILE: u32 = 0o600;

    /// Makes `path` and any missing parent with mode 0700.
    pub(super) fn make_tree(path: &Path) -> io::Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(path)
    }

    /// `act` once: a deleted name is free at once.
    pub(super) fn past_deletion<T>(
        _: &Path,
        mut act: impl FnMut() -> io::Result<T>,
    ) -> io::Result<T> {
        act()
    }

    pub(super) use make_tree as key_tree;
    pub(super) use new_file as new_key_file;

    /// Makes `path`, then takes the group and other bits off it when it already had them. An
    /// owner bit is never added.
    pub(super) fn directory(path: &Path) -> io::Result<()> {
        make_tree(path)?;
        let mode = std::fs::metadata(path)?.permissions().mode() & 0o7777;
        if mode & 0o077 == 0 {
            return Ok(());
        }
        std::fs::set_permissions(path, Permissions::from_mode(mode & 0o7700))
    }

    /// A new file with mode 0600.
    pub(super) fn new_file(path: &Path) -> io::Result<File> {
        File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(FILE)
            .open(path)
    }

    /// Makes `path` with mode 0600; one another start made in between is kept.
    pub(super) fn file(path: &Path) -> io::Result<()> {
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(FILE)
            .open(path)
            .map(drop)
    }

    /// Takes `path` to the owner-only mode when it is wider or narrower. An unchanged mode writes
    /// nothing, since a write moves the change time a lease is judged by.
    pub(super) fn narrowed(path: &Path) -> io::Result<()> {
        if std::fs::metadata(path)?.permissions().mode() & 0o7777 == FILE {
            return Ok(());
        }
        std::fs::set_permissions(path, Permissions::from_mode(FILE))
    }
}

/// The access lists.
#[cfg(windows)]
mod windows {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use lgwks_macros::Error;
    use lgwks_std::fs::capability::Dir;
    use lgwks_std::fs::private::{self, Owner, PrivateError};

    use super::Named;

    /// The Administrators group, which owns what an elevated process makes with no owner named.
    const ADMINISTRATORS: &str = "S-1-5-32-544";

    /// What `SQLite` may leave beside a database.
    const BESIDE: [&str; 3] = ["-wal", "-shm", "-journal"];

    /// `ERROR_DELETE_PENDING`, which the held directory of the estate keeps apart from the above.
    const DELETE_PENDING: i32 = 303;

    /// How long a file may take to go: about as long as `SQLite` itself tries again (`winRetryIoerr`).
    const GOING_WITHIN: Duration = Duration::from_secs(2);

    /// The way on from a state directory, or a file in one, that is not the person's alone: a new
    /// one, whatever made the old one so. It takes no elevated prompt and changes no list.
    pub(super) const STATE: &str = "Set LARRY_STATE_DIR to a folder that does not exist yet, or rename this \
        state folder: larry then makes a new one that only you can open. After that, \
        `larry restore <old folder>\\executor.db` brings the old store along";

    /// The way on from a journal key file that is not the person's alone.
    pub(super) const KEY: &str = "Set LARRY_JOURNAL_KEY_FILE to a file that does not exist yet, or rename \
        this one: larry then makes a new key that only you can open. After that, `larry key rotate` \
        starts new receipts, and a run cut short under the old key cannot go on";

    /// The way on from the directory of the key file, or from a file larry keeps beside it.
    pub(super) const KEY_FOLDER: &str = "Set LARRY_JOURNAL_KEY_FILE to a file in a folder that \
        only you can open, or that does not exist yet. If larry then makes a new key, `larry key rotate` \
        starts new receipts";

    /// A file or a directory that is not shown to be the user's alone, and what to do about it.
    #[derive(Debug, Error)]
    #[error("{} is refused: {cause}. {}", path.display(), remedy(advice, cause))]
    struct NotPrivate {
        /// What was asked for, from the root on.
        path: PathBuf,
        /// The way on when others may open it: [`STATE`], [`KEY`] or [`KEY_FOLDER`].
        advice: &'static str,
        /// What says otherwise.
        #[source]
        cause: PrivateError,
    }

    /// What a person does about `cause`.
    const fn remedy(advice: &'static str, cause: &PrivateError) -> &'static str {
        match *cause {
            PrivateError::NoAccessControl => {
                "Keep it on a drive formatted NTFS or ReFS, as the one Windows is on"
            }
            PrivateError::Link => "Name what it leads to",
            PrivateError::Exists
            | PrivateError::WrongKind
            | PrivateError::Unsupported
            | PrivateError::Io { .. } => "Name another one",
            PrivateError::OtherOwner { .. }
            | PrivateError::OtherAccess { .. }
            | PrivateError::NoAccessList
            | PrivateError::Unreadable { .. }
            | _ => advice,
        }
    }

    /// `cause` about `path`, with the kind a caller reads. An error of the system's own passes
    /// as it is.
    pub(super) fn refused(path: &Path, advice: &'static str, cause: PrivateError) -> io::Error {
        if let PrivateError::Io { source, .. } = cause {
            return source;
        }
        let kind = if matches!(cause, PrivateError::Exists) {
            io::ErrorKind::AlreadyExists
        } else if matches!(cause, PrivateError::NoAccessControl) {
            io::ErrorKind::Unsupported
        } else {
            io::ErrorKind::PermissionDenied
        };
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        io::Error::new(
            kind,
            NotPrivate {
                path,
                advice,
                cause,
            },
        )
    }

    /// What holds the name `path`. A folder that does not say leaves the refusal as it is.
    fn named(path: &Path) -> Named {
        let Ok(full) = std::path::absolute(path) else {
            return Named::Kept;
        };
        let (Some(folder), Some(name)) = (full.parent(), full.file_name().and_then(OsStr::to_str))
        else {
            return Named::Kept;
        };
        match Dir::open(folder).map(|folder| folder.kind(name)) {
            Ok(Err(cause)) if cause.raw_os_error() == Some(DELETE_PENDING) => Named::Going,
            Ok(Err(cause)) if cause.kind() == io::ErrorKind::NotFound => Named::Free,
            Ok(Ok(_) | Err(_)) | Err(_) => Named::Kept,
        }
    }

    /// Does `act` on `path`, again for [`GOING_WITHIN`] while the file there is being deleted.
    pub(super) fn past_deletion<T>(
        path: &Path,
        act: impl FnMut() -> io::Result<T>,
    ) -> io::Result<T> {
        super::tried(GOING_WITHIN, act, || named(path)).map_err(|cause| {
            if cause.kind() != io::ErrorKind::ResourceBusy {
                return cause;
            }
            let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            let said = format!("{} {cause}", path.display());
            io::Error::new(io::ErrorKind::ResourceBusy, said)
        })
    }

    /// `cause` of a path that is there and was not opened as the person's alone. One the system
    /// keeps this shell out of is another's too: an elevated program may have made it.
    fn unopened(path: &Path, cause: io::Error) -> io::Error {
        match cause {
            denied
                if denied.kind() == io::ErrorKind::PermissionDenied
                    && denied.get_ref().is_none() =>
            {
                let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
                let said = format!("{} is refused: {denied}. {STATE}", path.display());
                io::Error::new(io::ErrorKind::PermissionDenied, said)
            }
            told => told,
        }
    }

    /// Refuses `file` unless it is the user's own. The estate also answers the Administrators
    /// group, to a process that makes such files itself. A normal shell of the same person refuses
    /// them, so an elevated one does too, and the person hears of it at the first chance.
    fn alone(file: &File) -> Result<(), PrivateError> {
        if matches!(private::check(file)?, Owner::User) {
            return Ok(());
        }
        Err(PrivateError::OtherOwner {
            owner: String::from(ADMINISTRATORS),
        })
    }

    /// Makes each missing level of `path`, the top one first.
    pub(super) fn make_tree(path: &Path) -> io::Result<()> {
        tree(path, STATE)
    }

    /// [`make_tree`] for the directory of the key file.
    pub(super) fn key_tree(path: &Path) -> io::Result<()> {
        tree(path, KEY_FOLDER)
    }

    /// [`make_tree`], with `advice` for a refusal.
    fn tree(path: &Path, advice: &'static str) -> io::Result<()> {
        let mut missing = Vec::new();
        for level in path.ancestors().filter(|level| *level != Path::new("")) {
            if level.try_exists()? {
                break;
            }
            missing.push(level);
        }
        for level in missing.into_iter().rev() {
            match private::create_dir(level) {
                // Another start made it in between.
                Ok(()) | Err(PrivateError::Exists) => {}
                Err(cause) => return Err(refused(level, advice, cause)),
            }
        }
        Ok(())
    }

    /// Opens `path` as the user's alone, once it is there.
    pub(super) fn directory(path: &Path) -> io::Result<()> {
        make_tree(path)?;
        private::open_dir(path)
            .and_then(|held| alone(&held))
            .map_err(|cause| unopened(path, refused(path, STATE, cause)))
    }

    /// A new file with the owner-only list.
    pub(super) fn new_file(path: &Path) -> io::Result<File> {
        past_deletion(path, || {
            private::create_file(path).map_err(|cause| refused(path, STATE, cause))
        })
    }

    /// [`new_file`] for a file beside the key file.
    pub(super) fn new_key_file(path: &Path) -> io::Result<File> {
        past_deletion(path, || {
            private::create_file(path).map_err(|cause| refused(path, KEY_FOLDER, cause))
        })
    }

    /// Makes `path` with the owner-only list; one another start made in between is kept.
    pub(super) fn file(path: &Path) -> io::Result<()> {
        match new_file(path) {
            Err(raced) if raced.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            made => made.map(drop),
        }
    }

    /// Reads whose `path`, a file of a state directory, is. No list is narrowed: whoever it named
    /// may have read the file.
    pub(super) fn narrowed(path: &Path) -> io::Result<()> {
        past_deletion(path, || {
            private::open_file(path)
                .and_then(|held| alone(&held))
                .map_err(|cause| refused(path, STATE, cause))
        })
        .map_err(|cause| unopened(path, cause))
    }

    /// Refuses the journal key file `file`, open at `path`, unless it is the user's alone.
    pub(crate) fn check(path: &Path, file: &File) -> io::Result<()> {
        alone(file).map_err(|cause| refused(path, KEY, cause))
    }

    /// `database` with `suffix` after its name.
    fn beside(database: &Path, suffix: &str) -> PathBuf {
        let mut name = database.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    }

    /// Reads whose `database` and the files beside it are. One that is not there is passed.
    pub(crate) fn store(database: &Path) -> io::Result<()> {
        super::narrowed(database)?;
        BESIDE
            .iter()
            .try_for_each(|suffix| super::narrowed(&beside(database, suffix)))
    }

    /// Makes the log and the index beside `database` when they are not there, and with `journal`
    /// the rollback journal, which `SQLite` writes to change from one mode to the other.
    pub(crate) fn log_files(database: &Path, journal: bool) -> io::Result<()> {
        BESIDE
            .iter()
            .filter(|suffix| journal || **suffix != "-journal")
            .try_for_each(|suffix| super::file(&beside(database, suffix)))
    }
}

/// The same promises on every system.
#[cfg(test)]
#[path = "sim_private.rs"]
mod sim;
#[cfg(all(test, windows))]
pub(crate) use sim::being_deleted;
#[cfg(test)]
pub(crate) use sim::{owners_alone, put};
