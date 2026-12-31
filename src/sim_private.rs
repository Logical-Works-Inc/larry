//! What the private files promise on every system: a new one is its owner's alone, one that is
//! there keeps what it holds, and one left wider is narrowed or refused.

use std::io::{self, Write as _};
use std::path::Path;

use super::{directory, file, make_tree, narrowed, new_file};
#[cfg(windows)]
use crate::executor::sim_tree::leftover;
use crate::executor::sim_tree::scratch;
use crate::sim_error::SimError;

/// Whether only its owner opens `path`.
#[cfg(unix)]
pub(crate) fn owners_alone(path: &Path) -> Result<bool, SimError> {
    use std::os::unix::fs::PermissionsExt as _;
    Ok(std::fs::metadata(path)?.permissions().mode() & 0o077 == 0)
}

/// Whether only its owner opens `path`, by the estate's own reading of its list.
#[cfg(windows)]
pub(crate) fn owners_alone(path: &Path) -> Result<bool, SimError> {
    use lgwks_std::fs::private::{open_dir, open_file};
    Ok(if std::fs::metadata(path)?.is_dir() {
        open_dir(path).is_ok()
    } else {
        open_file(path).is_ok()
    })
}

/// Writes `bytes` to a new file at `path`, its owner's alone, as larry leaves one: an elevated
/// process that names no owner makes it the Administrators group's.
pub(crate) fn put(path: &Path, bytes: &[u8]) -> io::Result<()> {
    new_file(path)?.write_all(bytes)
}

/// Every missing level is made its owner's, and a second call opens the same tree in silence.
#[test]
fn every_missing_level_is_made_its_owners_alone() -> Result<(), SimError> {
    let base = scratch("private-tree")?;
    let deep = base.join("a").join("b").join("c");
    for _ in 0..2 {
        directory(&deep)?;
        make_tree(&deep)?;
    }
    for level in ["a", "a/b", "a/b/c"] {
        assert!(owners_alone(&base.join(level))?, "{level}");
    }
    Ok(())
}

/// A new file is its owner's alone, its name is taken once, and [`file`] keeps what is there.
#[test]
fn a_new_file_is_its_owners_alone_and_is_made_once() -> Result<(), SimError> {
    let base = scratch("private-file")?;
    let path = base.join("key");
    new_file(&path)?.write_all(b"held")?;
    assert!(owners_alone(&path)?);
    assert_eq!(
        new_file(&path).map(drop).map_err(|cause| cause.kind()),
        Err(io::ErrorKind::AlreadyExists)
    );
    file(&path)?;
    narrowed(&path)?;
    assert_eq!(std::fs::read(&path)?, b"held");
    let empty = base.join("store");
    file(&empty)?;
    assert!(owners_alone(&empty)?);
    assert_eq!(std::fs::metadata(&empty)?.len(), 0);
    narrowed(&base.join("none"))?;
    assert!(!base.join("none").exists(), "a missing file is left so");
    Ok(())
}

/// Windows: a directory or a file that took its list from the one above it is refused and stays as
/// it was, and both refusals name one way on.
#[cfg(windows)]
#[test]
fn what_inherits_a_wider_list_is_refused_and_left_as_it_was() -> Result<(), SimError> {
    let open = leftover("larry-wide", "held.txt")?;
    let held = open.join("held.txt");
    for _ in 0..2 {
        for (at, refused) in [(&*open, directory(&open)), (&*held, narrowed(&held))] {
            let cause = refused.err().ok_or(SimError::Missing("a refusal"))?;
            assert_eq!(cause.kind(), io::ErrorKind::PermissionDenied, "{cause}");
            let said = cause.to_string();
            assert!(said.starts_with(&at.display().to_string()), "{said}");
            assert!(said.ends_with(super::windows::STATE), "{said}");
        }
    }
    assert_eq!(std::fs::read(&held)?, b"left by a dead run");
    Ok(())
}

/// Windows: whatever makes a path not the person's alone, the refusal names the same way on, names
/// the path from the root on, and holds nothing that changes an owner or a list or asks for an
/// elevated prompt: `.` may be a folder of the system's own.
#[cfg(windows)]
#[test]
fn every_refusal_for_others_names_one_way_on_and_no_change_of_a_list() -> Result<(), SimError> {
    use super::windows::{KEY, KEY_FOLDER, STATE, refused};
    use lgwks_std::fs::private::PrivateError;

    let causes = || {
        [
            PrivateError::OtherOwner {
                owner: String::from("S-1-5-32-544"),
            },
            PrivateError::OtherAccess {
                who: String::from("S-1-1-0"),
                rights: 0x1f_01ff,
            },
            PrivateError::NoAccessList,
            PrivateError::Unreadable { what: "its list" },
        ]
    };
    let here = std::env::current_dir()?.display().to_string();
    for advice in [STATE, KEY, KEY_FOLDER] {
        for cause in causes() {
            let said = refused(Path::new("."), advice, cause).to_string();
            assert!(said.starts_with(&here), "{said}");
            assert!(said.ends_with(advice), "{said}");
            for never in ["icacls", "takeown", "setowner", "grant", "elevated"] {
                assert!(!said.contains(never), "{said}");
            }
        }
    }
    for (cause, says) in [
        (PrivateError::Link, "Name what it leads to"),
        (PrivateError::NoAccessControl, "NTFS or ReFS"),
    ] {
        let said = refused(Path::new("."), STATE, cause).to_string();
        assert!(said.contains(says) && !said.contains(STATE), "{said}");
    }
    Ok(())
}

/// Windows: a refused key file is told apart from a state directory: a new key is its way on.
#[cfg(windows)]
#[test]
fn a_refused_key_file_names_the_way_to_a_new_key() -> Result<(), SimError> {
    let open = leftover("larry-wide-key", "key")?;
    let key = open.join("key");
    let refused = super::check(&key, &std::fs::File::open(&key)?);
    let cause = refused.err().ok_or(SimError::Missing("a refusal"))?;
    assert_eq!(cause.kind(), io::ErrorKind::PermissionDenied, "{cause}");
    assert!(cause.to_string().ends_with(super::windows::KEY), "{cause}");
    Ok(())
}

/// Windows: what another program makes in a private directory is refused exactly when it is not the
/// user's own. In an elevated process it is the Administrators group's, which the estate accepts
/// there and Larry does not.
#[cfg(windows)]
#[test]
fn what_an_elevated_program_made_is_refused_to_it_too() -> Result<(), SimError> {
    use lgwks_std::fs::private::{Owner, check};

    let base = scratch("private-elevated")?;
    let made = base.join("made");
    std::fs::write(&made, b"")?;
    let owner = check(&std::fs::File::open(&made)?);
    let taken = narrowed(&made);
    if matches!(owner, Ok(Owner::User)) {
        taken?;
        return Ok(());
    }
    let cause = taken.err().ok_or(SimError::Missing("a refusal"))?;
    assert!(
        cause.to_string().ends_with(super::windows::STATE),
        "{cause}"
    );
    Ok(())
}

/// Windows: the files `SQLite` keeps beside a store are made as the person's, and one that is there
/// is left as it is.
#[cfg(windows)]
#[test]
fn the_files_beside_a_store_are_the_persons_before_sqlite_looks() -> Result<(), SimError> {
    let base = scratch("private-log")?;
    let store = base.join("store.db");
    put(&store, b"")?;
    put(&base.join("store.db-wal"), b"held")?;
    super::log_files(&store, false)?;
    assert!(!base.join("store.db-journal").exists());
    super::log_files(&store, true)?;
    for name in ["store.db-wal", "store.db-shm", "store.db-journal"] {
        assert!(owners_alone(&base.join(name))?, "{name}");
    }
    assert_eq!(std::fs::read(base.join("store.db-wal"))?, b"held");
    super::store(&store)?;
    Ok(())
}

/// A refusal is asked about again while the name is going. A file that stays, and a name that stays
/// free, as in a folder nobody may write to, are refused in the system's words and soon. No answer
/// but that of the call lets a file pass.
#[test]
fn a_refusal_is_asked_again_only_while_its_file_is_going() -> Result<(), SimError> {
    use super::Named::{Free, Going, Kept};
    use super::{ACCESS_DENIED, CLOSED_AFTER, Named, tried};
    use std::time::Duration;

    // What the call answered in the end, and how often it was made. It passes at call `after`.
    let run = |within, names: &[Named], after: usize| {
        let (mut calls, mut names) = (0_usize, names.iter().copied());
        let mut last = Kept;
        let done = tried(
            within,
            || {
                calls = calls.saturating_add(1);
                if calls > after {
                    return Ok(());
                }
                Err(io::Error::from_raw_os_error(ACCESS_DENIED))
            },
            || {
                if let Some(next) = names.next() {
                    last = next;
                }
                last
            },
        );
        (
            done.map_err(|cause| (cause.kind(), cause.raw_os_error())),
            calls,
        )
    };
    let (long, denied) = (Duration::from_secs(600), Some(ACCESS_DENIED));
    let closed = io::Error::from_raw_os_error(ACCESS_DENIED).kind();
    assert_eq!(run(long, &[Going, Going, Free], 3), (Ok(()), 4));
    // A new file between the call and the question is not the one refused.
    assert_eq!(run(long, &[Going, Kept, Going, Kept, Kept], 5), (Ok(()), 6));
    let bound = usize::try_from(CLOSED_AFTER)?;
    let none = Duration::ZERO;
    for name in [Kept, Free] {
        let refused = Err((closed, denied));
        assert_eq!(run(long, &[name], 99), (refused, bound), "{name:?}");
        assert_eq!(run(none, &[name], 99), (refused, 1), "{name:?}");
    }
    let busy = io::ErrorKind::ResourceBusy;
    assert_eq!(run(none, &[Going], 99), (Err((busy, None)), 1));
    // Every other refusal is told at once.
    let mut calls = 0_u32;
    let other = tried(
        long,
        || -> io::Result<()> {
            calls = calls.saturating_add(1);
            Err(io::ErrorKind::PermissionDenied.into())
        },
        || Going,
    );
    assert_eq!(
        (other.map_err(|cause| cause.kind()), calls),
        (Err(io::ErrorKind::PermissionDenied), 1)
    );
    Ok(())
}

/// Windows: a file at `path` that is being deleted for as long as the answer is held. The other
/// handle deletes it as it closes (`FILE_FLAG_DELETE_ON_CLOSE`), the older way that keeps the name
/// until the last handle is closed. The standard library's `remove_file` asks for the POSIX way,
/// which frees the name at once and so shows this state only for an instant.
#[cfg(windows)]
pub(crate) fn being_deleted(path: &Path) -> Result<std::fs::File, SimError> {
    use std::os::windows::fs::OpenOptionsExt as _;
    /// `DELETE`, the right to remove the file.
    const DELETE: u32 = 0x0001_0000;
    /// `FILE_FLAG_DELETE_ON_CLOSE`.
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;

    put(path, b"")?;
    let held = std::fs::File::open(path)?;
    let deleter = std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(DELETE_ON_CLOSE)
        .open(path)?;
    drop(deleter);
    let refused = std::fs::File::open(path).map(drop);
    assert_eq!(
        refused.map_err(|cause| cause.raw_os_error()),
        Err(Some(5)),
        "Windows says of it what it says of a closed file"
    );
    Ok(held)
}

/// Windows: a journal, a log or an index that is being deleted is no refusal once it is gone, for
/// every call that opens or makes one, and never the way on from a file of another person.
#[cfg(windows)]
#[test]
fn a_file_on_its_way_out_is_waited_for_and_is_no_refusal() -> Result<(), SimError> {
    use super::past_deletion;
    use lgwks_std::fs::private::open_file;

    let base = scratch("private-going")?;
    for suffix in ["-journal", "-wal", "-shm"] {
        let path = base.join(format!("store.db{suffix}"));
        let mut held = Some(being_deleted(&path)?);
        let mut asked = 0_u32;
        let opened = past_deletion(&path, || {
            asked = asked.saturating_add(1);
            if asked == 3 {
                held = None;
            }
            std::fs::File::open(&path).map(drop)
        });
        assert_eq!(
            opened.map_err(|cause| cause.kind()),
            Err(io::ErrorKind::NotFound),
            "{suffix}: it is gone"
        );
        assert_eq!(asked, 3, "{suffix}: asked until it was");
        for act in [narrowed, file] {
            let held = being_deleted(&path)?;
            let mut acted = None;
            std::thread::scope(|scope| {
                scope.spawn(|| acted = Some(act(&path)));
                drop(held);
            });
            acted.ok_or(SimError::Missing("the answer of the thread"))??;
        }
        assert!(open_file(&path).is_ok(), "{suffix}: made as the person's");
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

/// Windows: a file that never goes is refused after a bound, with what to do about it and not with
/// the way on from a file of another person.
#[cfg(windows)]
#[test]
fn a_file_that_stays_on_its_way_out_is_refused_by_its_own_text() -> Result<(), SimError> {
    let base = scratch("private-stuck")?;
    let store = base.join("store.db");
    put(&store, b"")?;
    let held = being_deleted(&base.join("store.db-journal"))?;
    for refused in [super::store(&store), super::log_files(&store, true)] {
        let cause = refused.err().ok_or(SimError::Missing("a refusal"))?;
        assert_eq!(cause.kind(), io::ErrorKind::ResourceBusy, "{cause}");
        let said = cause.to_string();
        assert!(said.contains("store.db-journal is being deleted"), "{said}");
        assert!(!said.contains("LARRY_STATE_DIR"), "{said}");
    }
    drop(held);
    super::store(&store)?;
    Ok(())
}

/// Windows: waiting lets nothing pass that is not the person's. A file others may open that takes
/// the name of a deleted one is refused, and so is a file closed to the person.
#[cfg(windows)]
#[test]
fn what_takes_the_name_of_a_deleted_file_is_judged_like_any_other() -> Result<(), SimError> {
    use super::windows::STATE;

    let base = scratch("private-planted")?;
    let path = base.join("store.db-journal");
    let open = leftover("larry-planted", "held.txt")?;
    let mut held = Some(being_deleted(&path)?);
    super::past_deletion(&path, || {
        // The other file takes the name between two tries.
        let refused = std::fs::File::open(&path).map(drop);
        if held.take().is_some() {
            std::fs::rename(open.join("held.txt"), &path)?;
        }
        refused
    })?;
    let wide = narrowed(&path);
    let cause = wide.err().ok_or(SimError::Missing("a refusal"))?;
    assert_eq!(cause.kind(), io::ErrorKind::PermissionDenied, "{cause}");
    assert!(cause.to_string().ends_with(STATE), "{cause}");
    assert_eq!(std::fs::read(&path)?, b"left by a dead run");

    // The list now names the system account alone.
    let closed = std::process::Command::new("icacls")
        .arg(&path)
        .args(["/inheritance:r", "/grant:r", "*S-1-5-18:F"])
        .output()?;
    assert!(closed.status.success(), "{closed:?}");
    let cause = narrowed(&path)
        .err()
        .ok_or(SimError::Missing("a refusal"))?;
    assert_eq!(cause.kind(), io::ErrorKind::PermissionDenied, "{cause}");
    let said = cause.to_string();
    assert!(
        said.ends_with(STATE) && !said.contains("being deleted"),
        "{said}"
    );
    Ok(())
}

/// Windows: a store whose journal another program still holds as it is deleted opens.
#[cfg(windows)]
#[test]
fn a_store_opens_while_its_journal_is_being_deleted() -> Result<(), SimError> {
    use crate::executor::Ledger;

    let state = scratch("private-journal-going")?;
    drop(Ledger::open(&state)?);
    for _ in 0..20 {
        let held = being_deleted(&state.join("executor.db-journal"))?;
        let mut opened = None;
        std::thread::scope(|scope| {
            scope.spawn(|| opened = Some(Ledger::open(&state).map(drop)));
            drop(held);
        });
        opened.ok_or(SimError::Missing("the answer of the thread"))??;
    }
    Ok(())
}
