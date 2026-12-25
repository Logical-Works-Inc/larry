//! What `larry restore` does with the names, links and owners it is given, and what a store does
//! that a link leads to (larry#1052, ADR 0269). The oracle is the file system's own answer: which
//! files are there after, whose they are and how long they grew.
//! Sources: SQLite "How To Corrupt An SQLite Database File" (1.3, 1.4, 2.5), CWE-59, CWE-282.

use std::path::Path;

use lgwks_deps::storefront::rusqlite::Connection;

use super::super::super::Ledger;
#[cfg(unix)]
use super::super::super::Shelves;
use super::super::remove_beside;
use super::super::{RestoreError, hold_store};
#[cfg(unix)]
use super::super::{lock_file, made_by_owner};
use super::{TestResult, fill, image, issue, restore, tenants};
use crate::executor::ExecError;
use crate::executor::sim_tree::scratch;
use crate::sim_error::SimError;

/// A backup in rollback mode copied over a store whose logs were removed, a host's connection
/// still open on it: the open is refused in about a second, not the store's own minute.
#[cfg(unix)]
#[test]
fn sim_restore_a_rollback_copy_beside_an_open_connection_does_not_hold_the_host_up() -> TestResult {
    let root = scratch("restore-rollback-cleared")?;
    let state = root.join("state");
    let store = state.join("executor.db");
    let backup = root.join("backup.db");
    let host = Ledger::open(&state)?;
    issue(&host, "acme", 1)?;
    host.conn
        .execute("VACUUM INTO ?1", [backup.display().to_string()])?;
    issue(&host, "mallory", 2)?;
    remove_beside(&store)?;
    std::fs::copy(&backup, &store)?;
    let asked = std::time::Instant::now();
    assert!(Ledger::open(&state).is_err());
    assert!(
        asked.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        asked.elapsed()
    );
    drop(host);
    restore(&state, &backup)?;
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme"]);
    Ok(())
}

/// A backup named by a link brings the log beside the file it leads to: a revocation that only
/// the log holds is not lost.
#[test]
fn sim_restore_a_backup_named_by_a_link_brings_its_log() -> TestResult {
    let root = scratch("restore-link")?;
    let (state, copied) = (root.join("state"), root.join("copied"));
    let ledger = Ledger::open(&state)?;
    issue(&ledger, "acme", 1)?;
    issue(&ledger, "mallory", 2)?;
    let reader = Connection::open(state.join("executor.db"))?;
    reader.execute_batch("BEGIN; SELECT * FROM tenant_keys")?;
    assert!(ledger.remove_tenant_key("mallory")?);
    image(&state, &copied)?;
    let latest = root.join("latest.db");
    crate::os_names::symlink(copied.join("executor.db"), &latest)?;
    let fresh = root.join("fresh");
    restore(&fresh, &latest)?;
    assert_eq!(tenants(&Ledger::open(&fresh)?)?, ["acme"]);
    Ok(())
}

/// A backup in rollback mode that another program was writing when it was killed is brought back
/// as it was before that transaction: its rollback journal comes along (larry#1083).
#[test]
fn sim_restore_a_backup_cut_short_in_a_transaction_brings_no_row_of_it() -> TestResult {
    const ROWS: usize = 400;
    let root = scratch("restore-hot-journal")?;
    let (state, backup, cut) = (root.join("state"), root.join("b.db"), root.join("cut.db"));
    let ledger = Ledger::open(&state)?;
    issue(&ledger, "acme", 1)?;
    for number in 1..=ROWS {
        fill(&ledger, number, 3_000)?;
    }
    ledger
        .conn
        .execute("VACUUM INTO ?1", [backup.display().to_string()])?;
    drop(ledger);
    let changed = |database: &Path| -> Result<i64, SimError> {
        let asked = "SELECT COUNT(*) FROM filler WHERE n < 0";
        Ok(Connection::open(database)?.query_row(asked, [], |row| row.get(0))?)
    };
    // A small cache has SQLite write pages of the open transaction into the file.
    let writer = Connection::open(&backup)?;
    writer.execute_batch("PRAGMA cache_size = 5; BEGIN; UPDATE filler SET n = -n")?;
    let journal = |database: &Path| database.with_extension("db-journal");
    std::fs::copy(&backup, &cut)?;
    assert!(changed(&cut)? > 0, "no uncommitted row is in the file");
    std::fs::copy(journal(&backup), journal(&cut))?;
    restore(&state, &cut)?;
    assert_eq!(changed(&state.join("executor.db"))?, 0);
    let store = Ledger::open(&state)?;
    assert_eq!(tenants(&store)?, ["acme"]);
    let rows: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM filler", [], |row| row.get(0))?;
    assert_eq!(usize::try_from(rows)?, ROWS);
    assert!(
        journal(&cut).is_file(),
        "the backup's journal was taken away"
    );
    Ok(())
}

/// A backup that is one of the files a restore clears, by its name or by a link, is refused and
/// still there.
#[test]
fn sim_restore_never_deletes_the_backup_it_was_given() -> TestResult {
    let root = scratch("restore-own-name")?;
    let state = root.join("state");
    issue(&Ledger::open(&state)?, "acme", 1)?;
    for name in ["executor.db.restore", "executor.db.restore-wal"] {
        let backup = state.join(name);
        std::fs::copy(state.join("executor.db"), &backup)?;
        let link = root.join(format!("link-to-{name}"));
        crate::os_names::symlink(&backup, &link)?;
        for given in [&backup, &link] {
            assert!(
                matches!(
                    restore(&state, given),
                    Err(ExecError::Restore(RestoreError::Backup { .. }))
                ),
                "{given:?}"
            );
            assert!(backup.is_file(), "{given:?}: the backup is gone");
        }
        std::fs::remove_file(backup)?;
    }
    Ok(())
}

/// A restore over a linked store takes the link's place, and the old store is still reached by the
/// name it is kept under, where it was. A link root made, which Linux lets no one else hard link,
/// is no obstacle: the kept name is a link of its own.
#[cfg(unix)]
#[test]
fn sim_restore_over_a_linked_store_keeps_the_old_one_where_it_is() -> TestResult {
    use std::os::unix::fs::{MetadataExt as _, symlink};

    let root = scratch("restore-over-link")?;
    let (state, volume) = (root.join("state"), root.join("volume"));
    issue(&Ledger::open(&volume)?, "acme", 1)?;
    let (real, backup) = (volume.join("executor.db"), root.join("backup.db"));
    std::fs::copy(&real, &backup)?;
    issue(&Ledger::open(&volume)?, "mallory", 2)?;
    drop(hold_store(&state)?);
    let link = state.join("executor.db");
    symlink(&real, &link)?;
    let made = link.symlink_metadata()?.ino();
    restore(&state, &backup)?;
    assert!(!link.is_symlink());
    let kept = state.join("executor.db.replaced");
    assert_eq!(std::fs::canonicalize(&kept)?, std::fs::canonicalize(&real)?);
    assert_ne!(
        kept.symlink_metadata()?.ino(),
        made,
        "the link itself was linked"
    );
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme"]);
    assert_eq!(tenants(&Ledger::open(&volume)?)?, ["acme", "mallory"]);
    Ok(())
}

/// Only the owner of the store restores over it. Root, which could, is refused before a
/// link the owner planted under the lock's name is followed, and the target keeps its owner.
#[cfg(unix)]
#[test]
fn sim_restore_is_refused_to_all_but_the_owner_of_the_store() -> TestResult {
    use std::os::unix::fs::{MetadataExt as _, chown, symlink};

    let root = scratch("restore-owner")?;
    let (state, backup) = (root.join("state"), root.join("backup.db"));
    issue(&Ledger::open(&state)?, "acme", 1)?;
    std::fs::copy(state.join("executor.db"), &backup)?;
    let made = std::fs::File::create(root.join("made"))?;
    made_by_owner(&made, &root)?;
    let victim = root.join("victim");
    std::fs::write(&victim, "root's")?;
    std::fs::remove_file(state.join("executor.db.lock"))?;
    symlink(&victim, state.join("executor.db.lock"))?;
    // An admin's link to the store: the directory's owner decides, not who made the link.
    let linked = root.join("linked");
    std::fs::create_dir(&linked)?;
    symlink(&backup, linked.join("executor.db"))?;
    made_by_owner(&made, &linked)?;
    if chown(&linked, Some(12_345), Some(12_345)).is_ok() {
        let refused = made_by_owner(&made, &linked);
        assert!(refused.is_err_and(|cause| cause.to_string().contains("as user 12345")));
    }
    if chown(state.join("executor.db"), Some(12_345), Some(12_345)).is_ok() {
        let refused = restore(&state, &backup);
        assert!(
            refused.is_err_and(|cause| cause.to_string().contains("run the restore as user 12345"))
        );
    } else {
        let refused = made_by_owner(&made, Path::new("/"));
        assert!(refused.is_err_and(|cause| cause.to_string().contains("belongs to user 0")));
    }
    assert_eq!(victim.metadata()?.uid(), made.metadata()?.uid());
    assert!(!state.join("executor.db.owner").exists());
    Ok(())
}

/// A lock file is made once, owner-only, for the owner of its directory, and opened again after;
/// one that cannot be opened is named.
#[cfg(unix)]
#[test]
fn sim_restore_a_lock_file_belongs_to_the_owner_of_its_directory() -> TestResult {
    use std::os::unix::fs::{MetadataExt as _, chown, symlink};

    let root = scratch("restore-lock-owner")?;
    let (state, lock) = (root.join("state"), root.join("state/executor.db.lock"));
    std::fs::create_dir(&state)?;
    let given = chown(&state, Some(12_345), Some(12_345));
    let owner = state.metadata()?.uid();
    assert_eq!(given.is_ok(), owner == 12_345);
    for _ in 0..2 {
        let made = lock_file(&lock)?.metadata()?;
        assert_eq!((made.uid(), made.mode() & 0o777), (owner, 0o600));
    }
    std::fs::remove_file(&lock)?;
    symlink(root.join("elsewhere"), &lock)?;
    let refused = lock_file(&lock);
    assert!(refused.is_err_and(|cause| cause.to_string().contains("executor.db.lock")));
    assert!(!root.join("elsewhere").exists(), "a link was followed");
    Ok(())
}

/// A store emptied under a host's open connection is refused in seconds, not the store's minute:
/// the host asks again by itself, and no later reload waits a minute behind this one.
#[test]
fn sim_restore_an_emptied_store_does_not_hold_the_host_up() -> TestResult {
    // Windows removes no log of an open store.
    let ways = if cfg!(unix) {
        &[true, false][..]
    } else {
        &[true][..]
    };
    for &logs_kept in ways {
        let root = scratch(&format!("restore-emptied-{logs_kept}"))?;
        issue(&Ledger::open(&root)?, "acme", 1)?;
        let host = Ledger::open(&root)?;
        if !logs_kept {
            remove_beside(&root.join("executor.db"))?;
        }
        std::fs::write(root.join("executor.db"), "")?;
        let asked = std::time::Instant::now();
        let opened = Ledger::open(&root).map(|store| tenants(&store));
        assert!(!matches!(opened, Ok(Ok(ref keys)) if !keys.is_empty()));
        assert!(
            asked.elapsed() < std::time::Duration::from_secs(20),
            "logs kept {logs_kept}: {:?}",
            asked.elapsed()
        );
        drop(host);
    }
    Ok(())
}

/// Many first opens of a store just restored, which is in rollback mode, all succeed: they take
/// turns at the change to WAL.
#[test]
fn sim_restore_many_first_opens_of_a_restored_store_all_succeed() -> TestResult {
    let root = scratch("restore-first-opens")?;
    let (state, backup) = (root.join("state"), root.join("backup.db"));
    issue(&Ledger::open(&state)?, "acme", 1)?;
    std::fs::copy(state.join("executor.db"), &backup)?;
    for round in 0..60 {
        restore(&state, &backup)?;
        let gate = std::sync::Barrier::new(16);
        let refused: Vec<String> = std::thread::scope(|scope| {
            let opens: Vec<_> = (0..16)
                .map(|_| {
                    scope.spawn(|| {
                        gate.wait();
                        Ledger::open(&state)
                            .map(drop)
                            .map_err(|cause| cause.to_string())
                    })
                })
                .collect();
            opens
                .into_iter()
                .filter_map(|open| match open.join() {
                    Ok(opened) => opened.err(),
                    Err(_) => Some(String::from("an open panicked")),
                })
                .collect()
        });
        assert!(refused.is_empty(), "round {round}: {refused:?}");
    }
    Ok(())
}

/// The state directory's `executor.db` is a link to a file elsewhere, where SQLite keeps the log:
/// leases bound that log too.
#[cfg(unix)]
#[test]
fn sim_restore_the_log_of_a_linked_store_stays_short() -> TestResult {
    let root = scratch("restore-linked-store")?;
    let (state, volume) = (root.join("state"), root.join("volume"));
    drop(Ledger::open(&volume)?);
    drop(hold_store(&state)?);
    std::os::unix::fs::symlink(volume.join("executor.db"), state.join("executor.db"))?;
    let shelves = Shelves::default();
    for number in 0..16 {
        fill(&Ledger::open_shelved(&shelves, &state)?, number, 1 << 20)?;
        let long = std::fs::metadata(volume.join("executor.db-wal"))?.len();
        assert!(long < 7 << 20, "turn {number}: the log is {long} bytes");
    }
    Ok(())
}

/// A held store lock refuses a restore and changes nothing; once it is let go the restore runs.
#[test]
fn sim_restore_is_refused_while_a_host_holds_the_store() -> TestResult {
    let root = scratch("restore-held")?;
    let state = root.join("state");
    issue(&Ledger::open(&state)?, "acme", 1)?;
    let backup = root.join("backup.db");
    std::fs::copy(state.join("executor.db"), &backup)?;
    issue(&Ledger::open(&state)?, "mallory", 2)?;
    let (host, beside) = (hold_store(&state)?, hold_store(&state)?);
    for held in [host, beside] {
        assert!(matches!(
            restore(&state, &backup),
            Err(ExecError::Restore(RestoreError::InUse))
        ));
        assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme", "mallory"]);
        drop(held);
    }
    restore(&state, &backup)?;
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme"]);
    Ok(())
}

/// Windows: a backup whose journal is being deleted is one a program is writing. The restore says
/// that it cannot read it and leaves the store as it was, and does not take it for one without.
#[cfg(windows)]
#[test]
fn sim_restore_a_backup_whose_journal_is_being_deleted_is_refused() -> TestResult {
    let root = scratch("restore-journal-going")?;
    let (state, backup) = (root.join("state"), root.join("backup"));
    for (folder, tenant) in [(&state, "acme"), (&backup, "beta")] {
        issue(&Ledger::open(folder)?, tenant, 1)?;
    }
    let journal = backup.join("executor.db-journal");
    let held = crate::private::being_deleted(&journal)?;
    let refused = restore(&state, &backup.join("executor.db"));
    assert!(
        matches!(
            &refused,
            Err(ExecError::Restore(RestoreError::Backup { path, .. })) if *path == journal
        ),
        "{refused:?}"
    );
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme"]);
    drop(held);
    restore(&state, &backup.join("executor.db"))?;
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["beta"]);
    Ok(())
}
