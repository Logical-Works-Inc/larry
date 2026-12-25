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
