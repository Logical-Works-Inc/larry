//! How long an open waits for a store that somebody else holds (larry#1052, larry#1068). `SQLite`
//! waits on the system's clock, so these tests measure it and are no simulations: each runs alone,
//! in the `serial-budget` lane of `.config/nextest.toml`.
//! Sources: SQLite "Write-Ahead Logging" (busy handling), "How To Corrupt An SQLite Database File"
//! (1.3, 1.4).

use std::path::{Path, PathBuf};
use std::sync::{Barrier, mpsc};
use std::time::{Duration, Instant};

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::seeded::Seeded;

use super::super::super::Ledger;
use super::super::super::epochs::known;
use super::super::{lock_file, remove_beside};
use super::{PAGE, TestResult, fill, issue, overwritten, restore, tenants};
use crate::executor::sim_tree::{Scratch, scratch};
use crate::private::put;
use crate::sim_error::SimError;

/// Far under the minute a store waits for its holder, far over any answer given at once.
const NO_WAIT: Duration = Duration::from_secs(20);

/// What an open of the store in `state` reads, or why it was refused.
fn read(state: &Path) -> Result<Vec<String>, String> {
    Ledger::open(state)
        .map_err(SimError::from)
        .and_then(|store| tenants(&store))
        .map_err(|cause| cause.to_string())
}

/// A backup in rollback mode, as `VACUUM INTO` and an earlier restore leave one, copied over a live
/// store, with the logs of that store removed first or left. An open is refused at once: it does
/// not wait for the connection that holds the store. A restore of the same backup then serves it.
fn a_rollback_copy_is_refused_without_a_wait(logs_kept: bool) -> TestResult {
    let root = scratch("restore-rollback")?;
    let (state, backup) = (root.join("state"), root.join("backup.db"));
    let host = Ledger::open(&state)?;
    issue(&host, "acme", 1)?;
    host.conn
        .execute("VACUUM INTO ?1", [backup.display().to_string()])?;
    issue(&host, "mallory", 2)?;
    if !logs_kept {
        remove_beside(&state.join("executor.db"))?;
    }
    std::fs::copy(&backup, state.join("executor.db"))?;
    let asked = Instant::now();
    let opened = Ledger::open(&state);
    assert!(asked.elapsed() < NO_WAIT, "{:?}", asked.elapsed());
    assert!(opened.is_err() && (!logs_kept || overwritten(&opened)));
    drop(host);
    restore(&state, &backup)?;
    assert_eq!(read(&state)?, ["acme"]);
    Ok(())
}

/// The copy lands on a store whose logs are there.
#[test]
fn a_backup_in_rollback_mode_over_a_live_store_is_refused_without_a_wait() -> TestResult {
    a_rollback_copy_is_refused_without_a_wait(true)
}

/// The logs were removed under a host's open connection, which Windows does not allow.
#[cfg(unix)]
#[test]
fn a_rollback_copy_beside_an_open_connection_does_not_hold_the_host_up() -> TestResult {
    a_rollback_copy_is_refused_without_a_wait(false)
}

/// Another program sits in a read, or in a write, for as long as it likes. A key change under
/// the reader is stored at once and settling returns under either, the store's own patience as
/// it was; once the program is gone, settling finishes and the guard is whole again.
#[test]
fn keys_change_while_another_program_holds_the_store() -> TestResult {
    let mut rng = Seeded::from_seed(0x1052_B057);
    for (round, hold) in ["BEGIN; SELECT * FROM tenant_keys", "BEGIN IMMEDIATE"]
        .into_iter()
        .cycle()
        .take(4)
        .enumerate()
    {
        let root = scratch("restore-pinned")?;
        let state = root.join("state");
        let ledger = Ledger::open(&state)?;
        issue(&ledger, "acme", 1)?;
        issue(&ledger, "mallory", 2)?;
        let backup = std::fs::read(state.join("executor.db"))?;
        fill(&ledger, 0, rng.index(16 * PAGE)?)?;
        let other = Connection::open(state.join("executor.db"))?;
        let reads = round.is_multiple_of(2);
        if !reads {
            // The change is stored, and its process died before it settled.
            assert!(ledger.draw_epoch("mallory", |writing| {
                writing.execute("DELETE FROM tenant_keys WHERE tenant = 'mallory'", [])
            })?);
        }
        other.execute_batch(hold)?;
        let asked = Instant::now();
        if reads {
            assert!(ledger.remove_tenant_key("mallory")?);
        }
        ledger.settle_keys()?;
        assert!(
            asked.elapsed() < NO_WAIT,
            "round {round}: waited {:?}",
            asked.elapsed()
        );
        assert_eq!(tenants(&ledger)?, ["acme"], "round {round}");
        assert_eq!(known(&ledger.conn)?, 2, "round {round}: it was held back");
        let patience: i64 = ledger
            .conn
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
        assert_eq!(patience, 60_000, "round {round}");
        other.execute_batch("ROLLBACK")?;
        ledger.settle_keys()?;
        assert_eq!(known(&ledger.conn)?, 1, "round {round}: settled");
        std::fs::write(state.join("executor.db"), &backup)?;
        assert!(overwritten(&Ledger::open(&state)), "round {round}");
    }
    Ok(())
}

/// A store emptied under a host's open connection is refused in seconds, not the store's minute:
/// the host asks again by itself, and no later reload waits a minute behind this one.
#[test]
fn an_emptied_store_does_not_hold_the_host_up() -> TestResult {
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
        let asked = Instant::now();
        let opened = read(&root);
        assert!(!matches!(opened, Ok(ref keys) if !keys.is_empty()));
        assert!(
            asked.elapsed() < NO_WAIT,
            "logs kept {logs_kept}: {:?}",
            asked.elapsed()
        );
        drop(host);
    }
    Ok(())
}

/// A program holds a store in rollback mode to itself. Six opens at once each wait their own time
/// and are refused together: none waits for another's turn.
#[test]
fn opens_of_a_store_another_program_holds_wait_side_by_side() -> TestResult {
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
    let (told, answers) = mpsc::sync_channel(6);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            let (told, start, state) = (told.clone(), &start, &state);
            scope.spawn(move || {
                start.wait();
                let asked = Instant::now();
                told.send((read(state), asked.elapsed()))
            });
        }
    });
    drop(told);
    let waited: Vec<_> = answers.iter().collect();
    assert_eq!(waited.len(), 6, "each open answered: {waited:?}");
    // One after another the last would answer after 30 s, five for each.
    for &(ref refused, took) in &waited {
        assert!(
            refused.as_ref().is_err_and(|said| said.contains("locked")),
            "{waited:?}"
        );
        assert!(took < NO_WAIT, "{waited:?}");
    }
    Ok(())
}

/// A store just restored, which is in rollback mode, so its next open changes it to WAL: the
/// scratch that holds it and its state directory.
fn restored(label: &str) -> Result<(Scratch, PathBuf), SimError> {
    let root = scratch(label)?;
    let (state, backup) = (root.join("state"), root.join("backup.db"));
    issue(&Ledger::open(&state)?, "acme", 1)?;
    std::fs::copy(state.join("executor.db"), &backup)?;
    restore(&state, &backup)?;
    Ok((root, state))
}

/// One open's turn at the change to WAL outlasts every patience, as its flushes do on a slow disk.
/// The opens behind it wait for their turn and none is refused.
#[test]
fn a_slow_turn_at_the_change_to_wal_refuses_no_open_behind_it() -> TestResult {
    let (_root, state) = restored("restore-slow-turn")?;
    let turn = lock_file(&state.join("executor.db.open-lock"))?;
    turn.lock()?;
    let (told, answers) = mpsc::sync_channel(4);
    let early = std::thread::scope(|scope| {
        for _ in 0..4 {
            let (told, state) = (told.clone(), &state);
            scope.spawn(move || told.send(read(state)));
        }
        // An open of a store with a schema gives a program that holds it one second.
        let early = answers.recv_timeout(Duration::from_secs(2));
        drop(turn);
        early
    });
    drop(told);
    let timeout = Err(mpsc::RecvTimeoutError::Timeout);
    assert_eq!(early, timeout, "one took no turn");
    let opened: Vec<_> = answers.iter().collect();
    assert_eq!(opened, vec![Ok(vec![String::from("acme")]); 4]);
    Ok(())
}

/// A neighbour holds the store for a moment, as its last close does while it folds the log, just when
/// an open gets the turn it waited two seconds for. The open has a patience of its own for that.
#[test]
fn an_open_that_waited_for_its_turn_still_waits_for_a_neighbour() -> TestResult {
    let (_root, state) = restored("restore-turn-patience")?;
    let turn = lock_file(&state.join("executor.db.open-lock"))?;
    turn.lock()?;
    let neighbour = Connection::open(state.join("executor.db"))?;
    let (told, answer) = mpsc::sync_channel(1);
    std::thread::scope(|scope| -> TestResult {
        let state = &state;
        scope.spawn(move || told.send(read(state)));
        let timeout = Err(mpsc::RecvTimeoutError::Timeout);
        assert_eq!(answer.recv_timeout(Duration::from_secs(2)), timeout);
        neighbour.execute_batch("BEGIN EXCLUSIVE")?;
        drop(turn);
        assert_eq!(answer.recv_timeout(Duration::from_millis(500)), timeout);
        neighbour.execute_batch("COMMIT")?;
        assert_eq!(answer.recv()?, Ok(vec![String::from("acme")]));
        Ok(())
    })
}

/// A program that sits in a read lets nobody change the mode. The first open of six waits its second
/// for it, and those behind it are refused with it, not a second each.
#[test]
fn a_line_of_opens_behind_a_program_is_refused_together() -> TestResult {
    let (_root, state) = restored("restore-line-refused")?;
    let program = Connection::open(state.join("executor.db"))?;
    program.execute_batch("BEGIN; SELECT * FROM tenant_keys")?;
    let (told, answers) = mpsc::sync_channel(6);
    let asked = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..6 {
            let (told, state) = (told.clone(), &state);
            scope.spawn(move || told.send(read(state)));
        }
    });
    let took = asked.elapsed();
    drop(told);
    let refused: Vec<_> = answers.iter().collect();
    assert_eq!(refused.len(), 6, "each open answered: {refused:?}");
    assert!(
        refused
            .iter()
            .all(|said| said.as_ref().is_err_and(|said| said.contains("locked"))),
        "{refused:?}"
    );
    assert!(took < Duration::from_secs(4), "one after another: {took:?}");
    program.execute_batch("COMMIT")?;
    assert_eq!(read(&state)?, ["acme"]);
    Ok(())
}
