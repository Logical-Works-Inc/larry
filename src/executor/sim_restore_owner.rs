//! Whose a store is before `SQLite` reads it, and that no file `SQLite` keeps beside one is made by
//! it (larry#1068, ADR 0274). The oracle is the file system's own answer: the bytes, the names and
//! the file identities before and after.
//! Sources: SQLite "Write-Ahead Logging" (the files), "Database File Format" (1.3.3), CWE-367,
//! CWE-59.

#[cfg(windows)]
use std::path::Path;
use std::sync::Barrier;
use std::time::{Duration, Instant};

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::fs::FileId;

use super::super::super::Ledger;
use super::super::super::epochs::{Asker, take_wal};
#[cfg(windows)]
use super::probe;
use super::{TestResult, issue, restore, tenants};
use crate::executor::sim_tree::scratch;
use crate::private::put;
use crate::sim_error::SimError;

/// What `SQLite` keeps beside a store.
const BESIDE: [&str; 3] = ["executor.db-wal", "executor.db-shm", "executor.db-journal"];

/// Empty files that wait where `SQLite` would make its log, its index and its journal are the ones
/// it uses, and a store of either kind, empty or in rollback mode with rows in it, changes mode
/// over them and loses none.
#[test]
fn sim_restore_the_files_made_beside_a_store_are_the_ones_sqlite_uses() -> TestResult {
    for held in [0_i64, 300] {
        let root = scratch("restore-made-beside")?;
        let store = root.join("executor.db");
        put(&store, b"")?;
        if held > 0 {
            Connection::open(&store)?.execute_batch(&format!(
                "CREATE TABLE kept(n INTEGER, b BLOB); \
                 WITH RECURSIVE count(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM count \
                 WHERE n < {held}) INSERT INTO kept SELECT n, zeroblob(500) FROM count"
            ))?;
        }
        for name in BESIDE {
            put(&root.join(name), b"")?;
        }
        let ids = || -> Result<[FileId; 2], SimError> {
            Ok([
                FileId::at(root.join("executor.db-wal"))?,
                FileId::at(root.join("executor.db-shm"))?,
            ])
        };
        let made = ids()?;
        let writing = Connection::open(&store)?;
        take_wal(&writing, Duration::from_secs(5), Asker::Command, 0)?;
        writing.execute_batch(
            "CREATE TABLE IF NOT EXISTS kept(n INTEGER, b BLOB); INSERT INTO kept VALUES (0, x'')",
        )?;
        assert_eq!(ids()?, made, "{held} rows: SQLite made its own");
        assert!(std::fs::metadata(root.join("executor.db-wal"))?.len() > 0);
        let rows = |store: &Connection| {
            store.query_row("SELECT COUNT(*) FROM kept", [], |row| row.get::<_, i64>(0))
        };
        assert_eq!(rows(&writing)?, held.saturating_add(1));
        drop(writing);
        assert_eq!(rows(&Connection::open(&store)?)?, held.saturating_add(1));
    }
    Ok(())
}

/// A program holds a store in rollback mode to itself. Six opens at once each wait their own time
/// and are refused together: none waits for another's turn.
#[test]
fn sim_restore_opens_of_a_store_another_program_holds_wait_side_by_side() -> TestResult {
    let root = scratch("restore-side-by-side")?;
    let state = root.join("state");
    crate::private::make_tree(&state)?;
    for name in ["executor.db", "executor.db-journal"] {
        put(&state.join(name), b"")?;
    }
    let other = Connection::open(state.join("executor.db"))?;
    other.execute_batch(
        "PRAGMA journal_mode = PERSIST; CREATE TABLE theirs(n INTEGER); BEGIN EXCLUSIVE",
    )?;
    let start = Barrier::new(6);
    let waited = std::thread::scope(|scope| {
        let opens: Vec<_> = (0..6)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    let asked = Instant::now();
                    let refused = Ledger::open(&state)
                        .map(drop)
                        .map_err(|said| said.to_string());
                    (refused, asked.elapsed())
                })
            })
            .collect();
        opens
            .into_iter()
            .map(|open| {
                open.join()
                    .map_err(|_panicked| SimError::Missing("an open's answer"))
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    // One after another the last would answer after 30 s, five for each.
    for &(ref refused, took) in &waited {
        assert!(
            refused.as_ref().is_err_and(|said| said.contains("locked")),
            "{waited:?}"
        );
        assert!(took < Duration::from_secs(20), "{waited:?}");
    }
    Ok(())
}

/// One open's turn at the change to WAL outlasts every patience, as its flushes do on a slow disk.
/// The opens behind it wait for their turn and none is refused.
#[test]
fn sim_restore_a_slow_turn_at_the_change_to_wal_refuses_no_open_behind_it() -> TestResult {
    let root = scratch("restore-slow-turn")?;
    let (state, backup) = (root.join("state"), root.join("backup.db"));
    issue(&Ledger::open(&state)?, "acme", 1)?;
    std::fs::copy(state.join("executor.db"), &backup)?;
    restore(&state, &backup)?;
    let turn = super::super::lock_file(&state.join("executor.db.open-lock"))?;
    turn.lock()?;
    let asked = Instant::now();
    let opened = std::thread::scope(|scope| {
        let mut opens = Vec::new();
        for _ in 0..4 {
            opens.push(scope.spawn(|| {
                let read = Ledger::open(&state)
                    .map_err(SimError::from)
                    .and_then(|store| tenants(&store));
                (read.map_err(|cause| cause.to_string()), asked.elapsed())
            }));
        }
        // An open of a store with a schema gives a program that holds it one second.
        while asked.elapsed() < Duration::from_secs(2) {
            std::thread::park_timeout(Duration::from_millis(50));
        }
        drop(turn);
        opens
            .into_iter()
            .map(|open| {
                open.join()
                    .map_err(|_panicked| SimError::Missing("an open's answer"))
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    for (read, took) in opened {
        assert_eq!(read, Ok(vec![String::from("acme")]), "after {took:?}");
        assert!(took >= Duration::from_secs(2), "it took no turn: {took:?}");
    }
    Ok(())
}

/// A neighbour holds the store for a moment, as its last close does while it folds the log, just when
/// an open gets the turn it waited two seconds for. The open has a patience of its own for that.
#[test]
fn sim_restore_an_open_that_waited_for_its_turn_still_waits_for_a_neighbour() -> TestResult {
    let root = scratch("restore-turn-patience")?;
    let (state, backup) = (root.join("state"), root.join("backup.db"));
    issue(&Ledger::open(&state)?, "acme", 1)?;
    std::fs::copy(state.join("executor.db"), &backup)?;
    restore(&state, &backup)?;
    let turn = super::super::lock_file(&state.join("executor.db.open-lock"))?;
    turn.lock()?;
    let neighbour = Connection::open(state.join("executor.db"))?;
    let until = |asked: Instant, millis: u64| {
        while asked.elapsed() < Duration::from_millis(millis) {
            std::thread::park_timeout(Duration::from_millis(5));
        }
    };
    let asked = Instant::now();
    let read = std::thread::scope(|scope| {
        let open = scope.spawn(|| {
            Ledger::open(&state)
                .map_err(SimError::from)
                .and_then(|store| tenants(&store))
                .map_err(|cause| cause.to_string())
        });
        until(asked, 2_000);
        neighbour.execute_batch("BEGIN EXCLUSIVE")?;
        drop(turn);
        until(asked, 2_500);
        neighbour.execute_batch("COMMIT")?;
        open.join()
            .map_err(|_panicked| SimError::Missing("an open's answer"))
    })?;
    assert_eq!(read, Ok(vec![String::from("acme")]));
    Ok(())
}

/// A program that sits in a read lets nobody change the mode. The first open of six waits its second
/// for it, and those behind it are refused with it, not a second each.
#[test]
fn sim_restore_a_line_of_opens_behind_a_program_is_refused_together() -> TestResult {
    let root = scratch("restore-line-refused")?;
    let (state, backup) = (root.join("state"), root.join("backup.db"));
    issue(&Ledger::open(&state)?, "acme", 1)?;
    std::fs::copy(state.join("executor.db"), &backup)?;
    restore(&state, &backup)?;
    let program = Connection::open(state.join("executor.db"))?;
    program.execute_batch("BEGIN; SELECT * FROM tenant_keys")?;
    let asked = Instant::now();
    let refused = std::thread::scope(|scope| {
        let mut opens = Vec::new();
        for _ in 0..6 {
            opens.push(scope.spawn(|| {
                Ledger::open(&state)
                    .map(drop)
                    .map_err(|cause| cause.to_string())
            }));
        }
        opens
            .into_iter()
            .map(|open| {
                open.join()
                    .map_err(|_panicked| SimError::Missing("an open's answer"))
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    let took = asked.elapsed();
    assert!(
        refused
            .iter()
            .all(|said| said.as_ref().is_err_and(|said| said.contains("locked"))),
        "{refused:?}"
    );
    assert!(took < Duration::from_secs(4), "one after another: {took:?}");
    program.execute_batch("COMMIT")?;
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme"]);
    Ok(())
}

/// The last connection to close folds the log into the store, so a copy of that one file holds
/// every key. On Windows the next open finds the same files, where a new one could be another's.
#[test]
fn sim_restore_the_last_close_leaves_every_key_in_the_file() -> TestResult {
    let root = scratch("restore-last-close")?;
    let state = root.join("state");
    let first = Ledger::open(&state)?;
    let second = Ledger::open(&state)?;
    let ids = || -> Result<[FileId; 2], SimError> {
        Ok([
            FileId::at(state.join("executor.db-wal"))?,
            FileId::at(state.join("executor.db-shm"))?,
        ])
    };
    let made = ids()?;
    issue(&first, "acme", 1)?;
    drop(first);
    issue(&second, "beta", 2)?;
    drop(second);
    let alone = root.join("alone");
    crate::private::make_tree(&alone)?;
    put(
        &alone.join("executor.db"),
        &std::fs::read(state.join("executor.db"))?,
    )?;
    assert_eq!(tenants(&Ledger::open(&alone)?)?, ["acme", "beta"]);
    if cfg!(windows) {
        assert_eq!(ids()?, made, "a close or an open made a file anew");
        assert_eq!(std::fs::metadata(state.join("executor.db-wal"))?.len(), 0);
    }
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme", "beta"]);
    Ok(())
}

/// Every name in `state` with its bytes.
#[cfg(windows)]
fn held(state: &Path) -> Result<Vec<(std::ffi::OsString, Vec<u8>)>, SimError> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(state)? {
        let entry = entry?;
        all.push((entry.file_name(), std::fs::read(entry.path())?));
    }
    all.sort();
    Ok(all)
}

/// Opens the store in `state` at each door and asserts that each refuses it, with `says`, before
/// `SQLite` wrote a byte or a file was made.
#[cfg(windows)]
fn every_door_refuses(state: &Path, backup: &Path, says: &str) -> TestResult {
    let before = held(state)?;
    let doors = [
        ("open", Ledger::open(state).map(drop)),
        ("restore", restore(state, backup).map(drop)),
        ("probe", probe(&state.join("executor.db")).map(drop)),
    ];
    for (door, answered) in doors {
        let said = answered.err().ok_or(SimError::Missing("a refusal"))?;
        let said = said.to_string();
        assert!(said.contains(says), "{door}: {said}");
    }
    assert!(held(state)? == before, "a refused store was touched");
    Ok(())
}

/// Windows: a store, a log, an index or a journal that others may open is refused by every door
/// with its bytes as they were and nothing made beside it. The store is of version 0 and in
/// rollback mode, which an open would change on both counts.
#[cfg(windows)]
#[test]
fn sim_restore_a_store_that_is_not_the_persons_is_refused_unread() -> TestResult {
    let root = scratch("restore-not-ours")?;
    let backup = root.join("backup.db");
    issue(&Ledger::open(&root.join("sound"))?, "acme", 1)?;
    std::fs::copy(root.join("sound").join("executor.db"), &backup)?;
    let old = root.join("old.db");
    Connection::open(&old)?.execute_batch("CREATE TABLE theirs(n INTEGER)")?;
    for (number, wide) in ["executor.db"].iter().chain(&BESIDE).enumerate() {
        let state = root.join(format!("state-{number}"));
        crate::private::make_tree(&state)?;
        // A file renamed in keeps the list it had in the folder it was made in.
        let open = crate::executor::sim_tree::leftover("larry-not-ours", "held.db")?;
        std::fs::copy(&old, open.join("held.db"))?;
        if *wide != "executor.db" {
            put(&state.join("executor.db"), &std::fs::read(&old)?)?;
        }
        std::fs::rename(open.join("held.db"), state.join(wide))?;
        every_door_refuses(&state, &backup, "LARRY_STATE_DIR")?;
    }
    Ok(())
}

/// Windows: a state directory or a store that is a link is refused and what it leads to is left
/// alone. A junction takes no privilege; a file link does, and a test that cannot make one fails.
#[cfg(windows)]
#[test]
fn sim_restore_a_linked_state_directory_or_store_is_refused_unread() -> TestResult {
    let root = scratch("restore-linked")?;
    let real = root.join("real");
    issue(&Ledger::open(&real)?, "acme", 1)?;
    let backup = root.join("backup.db");
    std::fs::copy(real.join("executor.db"), &backup)?;
    let says = "Name what it leads to";

    let junction = root.join("junction");
    let made = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .args([plain(&junction), plain(&real)])
        .output()?;
    assert!(
        made.status.success() && std::fs::symlink_metadata(&junction)?.is_symlink(),
        "no junction was made: {}",
        String::from_utf8_lossy(&made.stderr)
    );
    let before = held(&real)?;
    for refused in [
        Ledger::open(&junction).map(drop),
        restore(&junction, &backup).map(drop),
    ] {
        let said = refused.err().ok_or(SimError::Missing("a refusal"))?;
        assert!(said.to_string().contains(says), "{said}");
    }
    assert!(
        held(&real)? == before,
        "the directory it leads to was touched"
    );

    let state = root.join("state");
    crate::private::make_tree(&state)?;
    crate::os_names::symlink(real.join("executor.db"), state.join("executor.db"))?;
    assert!(std::fs::symlink_metadata(state.join("executor.db"))?.is_symlink());
    every_door_refuses(&state, &backup, says)?;
    assert!(held(&real)? == before, "the store it leads to was touched");
    assert_eq!(tenants(&Ledger::open(&real)?)?, ["acme"]);
    Ok(())
}

/// `path` without the prefix `cmd` does not read.
#[cfg(windows)]
fn plain(path: &Path) -> String {
    let spelled = path.display().to_string();
    spelled
        .strip_prefix(r"\\?\")
        .map_or_else(|| spelled.clone(), String::from)
}

/// How many rows each table of the store at `database` holds.
#[cfg(windows)]
fn rows(database: &Path) -> Result<Vec<(String, i64)>, SimError> {
    let store = Connection::open(database)?;
    let mut named = store.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
    let mut all = named
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|name| {
            let name = name?;
            let count = format!("SELECT COUNT(*) FROM \"{name}\"");
            Ok((name, store.query_row(&count, [], |row| row.get(0))?))
        })
        .collect::<Result<Vec<_>, SimError>>()?;
    all.sort();
    Ok(all)
}

/// Windows: the advice of a refusal, followed from start to end with no command but larry's own. A
/// store is refused for its whole folder or for its log alone, and its last rows are only in that
/// log, as a killed process leaves them. Its folder is renamed, or a new one is named; larry makes
/// the new one, and a restore of the old store finds every row there, the person's alone.
#[cfg(windows)]
#[test]
fn sim_restore_the_way_on_from_a_refused_store_keeps_every_row() -> TestResult {
    let root = scratch("restore-way-on")?;
    let live = root.join("live");
    issue(&Ledger::open(&live)?, "acme", 1)?;
    let ledger = Ledger::open(&live)?;
    issue(&ledger, "beta", 2)?;
    for number in 0..40 {
        super::fill(&ledger, number, 3_000)?;
    }
    let every = rows(&live.join("executor.db"))?;
    let (store, log) = (
        std::fs::read(live.join("executor.db"))?,
        std::fs::read(live.join("executor.db-wal"))?,
    );
    drop(ledger);
    put(&root.join("alone.db"), &store)?;
    assert_ne!(rows(&root.join("alone.db"))?, every, "the log holds none");

    for (whole, renamed) in [(true, true), (true, false), (false, true), (false, false)] {
        let told = format!("whole {whole}, renamed {renamed}");
        let open = crate::executor::sim_tree::leftover("larry-way-on", "held")?;
        let state = if whole {
            open.join("state")
        } else {
            root.join(format!("state-{renamed}"))
        };
        if whole {
            std::fs::create_dir(&state)?;
            std::fs::write(state.join("executor.db"), &store)?;
        } else {
            crate::private::make_tree(&state)?;
            put(&state.join("executor.db"), &store)?;
        }
        std::fs::write(open.join("held"), &log)?;
        std::fs::rename(open.join("held"), state.join("executor.db-wal"))?;

        let refused = Ledger::open(&state).map(drop);
        let said = refused.err().ok_or(SimError::Missing("a refusal"))?;
        assert!(
            said.to_string().contains("LARRY_STATE_DIR"),
            "{told}: {said}"
        );
        let aside = state.with_file_name("state-old");
        let (old, new) = if renamed {
            std::fs::rename(&state, &aside)?;
            assert!(tenants(&Ledger::open(&state)?)?.is_empty(), "{told}: new");
            (&aside, &state)
        } else {
            (&state, &aside)
        };
        let before = held(old)?;
        restore(new, &old.join("executor.db"))?;
        assert!(held(old)? == before, "{told}: the old store was touched");
        assert_eq!(tenants(&Ledger::open(new)?)?, ["acme", "beta"], "{told}");
        assert!(crate::private::owners_alone(new)?, "{told}");
        for entry in std::fs::read_dir(new)? {
            let path = entry?.path();
            assert!(crate::private::owners_alone(&path)?, "{told}: {path:?}");
        }
        assert_eq!(rows(&new.join("executor.db"))?, every, "{told}");
        if !whole {
            std::fs::remove_dir_all(&aside)?;
        }
    }
    Ok(())
}

/// Windows: a store whose writer was killed with part of a change in the file comes along with the
/// journal that takes the change back.
#[cfg(windows)]
#[test]
fn sim_restore_a_change_cut_short_is_taken_back_in_the_new_store() -> TestResult {
    let root = scratch("restore-cut-short")?;
    let live = root.join("live");
    let ledger = Ledger::open(&live)?;
    issue(&ledger, "acme", 1)?;
    for number in 0..200 {
        super::fill(&ledger, number, 3_000)?;
    }
    drop(ledger);
    let writing = Connection::open(live.join("executor.db"))?;
    writing.execute_batch(
        "PRAGMA journal_mode = DELETE; PRAGMA cache_size = 1; BEGIN IMMEDIATE; \
         UPDATE filler SET n = -1",
    )?;
    let old = root.join("old");
    crate::private::make_tree(&old)?;
    for name in ["executor.db", "executor.db-journal"] {
        put(&old.join(name), &std::fs::read(live.join(name))?)?;
    }
    drop(writing);
    let changed = |store: &Path| -> Result<i64, SimError> {
        Ok(Connection::open(store)?.query_row(
            "SELECT COUNT(*) FROM filler WHERE n < 0",
            [],
            |row| row.get(0),
        )?)
    };
    put(
        &root.join("alone.db"),
        &std::fs::read(old.join("executor.db"))?,
    )?;
    assert!(
        changed(&root.join("alone.db"))? > 0,
        "nothing was cut short"
    );
    let new = root.join("new");
    restore(&new, &old.join("executor.db"))?;
    assert_eq!(changed(&new.join("executor.db"))?, 0);
    assert_eq!(tenants(&Ledger::open(&new)?)?, ["acme"]);
    Ok(())
}
