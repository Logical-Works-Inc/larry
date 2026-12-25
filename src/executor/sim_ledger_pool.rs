//! Reuse of the store's connections (larry#910): a store opened again is served by a
//! connection already opened and migrated, never one on a file that was replaced, never two
//! callers on one connection, and never more than the shelf's bound. A temporary table lives
//! in one connection alone, so it names which connection served a lease. Sources: SQLite
//! "The Schema Table" (each new connection reads and parses the schema), SQLite "Temporary
//! Databases", CWE-672 (operation on a resource after expiration or release), CWE-770.

use std::path::Path;

use lgwks_deps::storefront::rusqlite;

use super::super::Ledger;
use super::super::Shelves;
use super::super::pool::{PER_STORE, STORES};
use crate::executor::sim_tree::scratch;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Rounds of removing and making the store again, so a reused inode number is drawn.
#[cfg(unix)]
const ROUNDS: i64 = 16;

/// Threads that open and drop the store at once.
const THREADS: usize = 64;

/// Opens each thread makes.
const OPENS: usize = 40;

/// Whether `connection` holds the temporary table `name`.
fn holds(connection: &rusqlite::Connection, name: &str) -> Result<bool, rusqlite::Error> {
    connection.query_row(
        "SELECT count(*) FROM temp.sqlite_master WHERE name = ?1",
        [name],
        |row| row.get::<_, i64>(0).map(|count| count == 1),
    )
}

/// The store under `state`.
fn database(state: &Path) -> std::path::PathBuf {
    state.join("executor.db")
}

/// A store opened again after its ledger is dropped is served by the connection that served
/// it before, which holds the temporary table the first lease made; other shelves and a
/// plain open never are, so no connection is shared by an owner that did not pass it in.
#[test]
fn sim_ledger_pool_a_store_reuses_its_connection() -> TestResult {
    let state = scratch("pool-reuse")?;
    let shelves = Shelves::default();
    {
        let first = Ledger::open_shelved(&shelves, &state)?;
        first.conn.execute_batch("CREATE TEMP TABLE marker(x)")?;
    }
    assert!(
        !holds(&Ledger::open(&state)?.conn, "marker")?,
        "a plain open was shelved"
    );
    let other = Shelves::default();
    assert!(!holds(
        &Ledger::open_shelved(&other, &state)?.conn,
        "marker"
    )?);
    let again = Ledger::open_shelved(&shelves, &state)?;
    assert!(
        holds(&again.conn, "marker")?,
        "the store opened a new connection"
    );
    assert_eq!(shelves.shelved(&database(&state)), 1);
    Ok(())
}

/// A store removed and made again at its path, for many rounds so an inode number comes
/// back, is served by a connection on the new file: the old file's table is gone and a write
/// lands in the file on disk.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_a_replaced_store_is_never_served_by_the_old_connection() -> TestResult {
    let state = scratch("pool-replaced")?;
    let shelves = Shelves::default();
    for round in 0..ROUNDS {
        {
            let old = Ledger::open_shelved(&shelves, &state)?;
            old.conn
                .execute_batch("CREATE TABLE probe(round INTEGER); CREATE TEMP TABLE old(x)")?;
            old.conn.execute("INSERT INTO probe VALUES (?1)", [round])?;
        }
        std::fs::remove_dir_all(&state)?;
        {
            let new = Ledger::open_shelved(&shelves, &state)?;
            assert!(
                !holds(&new.conn, "old")?,
                "round {round}: the old connection served"
            );
            let probes: i64 = new.conn.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'probe'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(probes, 0, "round {round}: the old file's table is read");
            new.conn.execute_batch("CREATE TABLE landed(x)")?;
        }
        let disk = rusqlite::Connection::open(database(&state))?;
        let landed: i64 = disk.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'landed'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(landed, 1, "round {round}: a write went to a removed file");
        drop(disk);
        std::fs::remove_dir_all(&state)?;
    }
    Ok(())
}

/// Ledgers held at once each have a connection of their own, the shelf keeps at most
/// `PER_STORE` of them, and the next opens reuse the shelved ones.
#[test]
fn sim_ledger_pool_leases_held_at_once_are_distinct_and_bounded() -> TestResult {
    let state = scratch("pool-bound")?;
    let shelves = Shelves::default();
    let held = (0..PER_STORE.saturating_add(4))
        .map(|_| Ledger::open_shelved(&shelves, &state))
        .collect::<Result<Vec<_>, _>>()?;
    for ledger in &held {
        // One shared connection would refuse the second table of this name.
        ledger.conn.execute_batch("CREATE TEMP TABLE mine(x)")?;
    }
    assert_eq!(shelves.shelved(&database(&state)), PER_STORE);
    drop(held);
    let again = (0..PER_STORE)
        .map(|_| Ledger::open_shelved(&shelves, &state))
        .collect::<Result<Vec<_>, _>>()?;
    for ledger in &again {
        assert!(
            holds(&ledger.conn, "mine")?,
            "an open did not reuse the shelf"
        );
    }
    assert_eq!(shelves.shelved(&database(&state)), PER_STORE);
    Ok(())
}

/// Threads opening one store at once never share a connection and never fail, and the shelf
/// stays within its bound.
#[test]
fn sim_ledger_pool_threads_at_once_never_share_a_connection() -> TestResult {
    let state = scratch("pool-threads")?;
    let shelves = Shelves::default();
    Ledger::open_shelved(&shelves, &state)?;
    let gate = std::sync::Barrier::new(THREADS);
    std::thread::scope(|scope| -> TestResult {
        let workers: Vec<_> = (0..THREADS)
            .map(|thread| {
                let (gate, state, shelves) = (&gate, &state, &shelves);
                scope.spawn(move || -> Result<(), String> {
                    gate.wait();
                    for open in 0..OPENS {
                        let ledger = Ledger::open_shelved(shelves, state)
                            .map_err(|error| error.to_string())?;
                        ledger
                            .conn
                            .execute_batch("CREATE TEMP TABLE claim(x); DROP TABLE temp.claim")
                            .map_err(|error| format!("thread {thread} open {open}: {error}"))?;
                    }
                    Ok(())
                })
            })
            .collect();
        for worker in workers {
            worker
                .join()
                .map_err(|panic| format!("a worker panicked: {panic:?}"))??;
        }
        Ok(())
    })?;
    assert!(shelves.shelved(&database(&state)) <= PER_STORE);
    Ok(())
}

/// A ledger dropped inside a transaction hands back a connection whose transaction the next
/// lease rolls back before use, so no half-made change is seen or committed.
#[test]
fn sim_ledger_pool_a_transaction_left_open_is_rolled_back() -> TestResult {
    let state = scratch("pool-open-transaction")?;
    let shelves = Shelves::default();
    {
        let ledger = Ledger::open_shelved(&shelves, &state)?;
        ledger
            .conn
            .execute_batch("CREATE TEMP TABLE marker(x); BEGIN IMMEDIATE; CREATE TABLE half(x);")?;
    }
    let next = Ledger::open_shelved(&shelves, &state)?;
    assert!(
        holds(&next.conn, "marker")?,
        "the connection was not reused"
    );
    assert!(next.conn.is_autocommit(), "the transaction is still open");
    let disk = rusqlite::Connection::open(database(&state))?;
    let half: i64 = disk.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name = 'half'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(half, 0, "a half-made change was committed");
    Ok(())
}

/// More stores than the bound each open, and at most `STORES` keep a shelf.
#[test]
fn sim_ledger_pool_the_stores_with_a_shelf_are_bounded() -> TestResult {
    let root = scratch("pool-stores")?;
    let shelves = Shelves::default();
    for store in 0..STORES.saturating_add(3) {
        Ledger::open_shelved(&shelves, &root.join(format!("state-{store}")))?;
        assert!(
            shelves.stores() <= STORES,
            "store {store}: {} shelves",
            shelves.stores()
        );
    }
    Ok(())
}
