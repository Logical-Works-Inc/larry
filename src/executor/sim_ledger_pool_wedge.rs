//! Reuse of the store's connections under replacement and churn (larry#910, larry#965): a lease
//! served after the store is replaced is never on the old file, concurrently held leases are
//! distinct connections that come back clean, a failed open leaves nothing on the shelf, and
//! stores whose every connection is held cannot push the shelves past their bound. The store is
//! replaced by a rename over its path, the way a restore of last night's backup replaces it.
//! Sources: SQLite "The Schema Table", CWE-672 (use of a resource after expiration or release),
//! CWE-770 (allocation without limits).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use lgwks_deps::storefront::rusqlite::{self, Connection};
use lgwks_std::seeded::Seeded;

#[cfg(unix)]
use super::super::pool::PER_STORE;
use super::super::pool::{FileId, Lease, STORES, Shelves};
use crate::executor::ExecError;
use crate::executor::sim_tree::{Scratch, scratch};
use crate::faults::tests::{Seen, collected};
use crate::faults::{Fault, Faults};
use crate::sim_error::SimError;

/// What an operator does to a running host's state directory, told at the ledger's door.
#[path = "sim_ledger_pool_stories.rs"]
mod stories;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Names each connection apart.
static CONNECTION: AtomicU64 = AtomicU64::new(0);

/// A store of generation `generation` under `dir`, put in place whole by a rename, so a reader
/// of the path sees the old file or the new one and never half of either.
fn replace(dir: &Scratch, generation: u64) -> Result<(), SimError> {
    let staged = dir.join(format!("staged-{generation}.db"));
    let connection = Connection::open(&staged)?;
    connection.execute_batch(&format!(
        "PRAGMA journal_mode = DELETE; CREATE TABLE gen(n INTEGER); INSERT INTO gen VALUES ({generation});"
    ))?;
    drop(connection);
    std::fs::rename(&staged, dir.join("pool.db"))?;
    Ok(())
}

/// The rollback a ledger's door asks of a connection.
fn roll_back(connection: &Connection) -> Result<(), rusqlite::Error> {
    connection.execute_batch("ROLLBACK")
}

/// A store and the shelves that serve it.
struct Store {
    /// The scratch directory holding the store.
    dir: Scratch,
    /// The store's file.
    database: PathBuf,
    /// The shelves under test.
    shelves: Shelves,
    /// The generation of the newest store that is wholly in place.
    #[cfg(unix)]
    published: AtomicU64,
    /// Where a refused rollback is reported.
    faults: Faults,
    /// What was reported there.
    seen: Seen,
}

impl Store {
    /// A store of generation 1.
    fn new(label: &str) -> Result<Store, SimError> {
        let dir = scratch(label)?;
        replace(&dir, 1)?;
        let (faults, seen) = collected(Some(&dir));
        let database = dir.join("pool.db");
        Ok(Store {
            dir,
            database,
            shelves: Shelves::default(),
            #[cfg(unix)]
            published: AtomicU64::new(1),
            faults,
            seen,
        })
    }

    /// Puts the next generation in place and publishes it once the rename is done.
    #[cfg(unix)]
    fn replace(&self) -> Result<u64, SimError> {
        let next = self.published.load(Ordering::SeqCst).saturating_add(1);
        replace(&self.dir, next)?;
        self.published.store(next, Ordering::SeqCst);
        Ok(next)
    }

    /// A lease on the store: an idle connection, or one opened and named.
    fn lease(&self) -> Result<Lease, ExecError> {
        let file = FileId::at(&self.database).map_err(ExecError::KeyStore)?.0;
        self.shelves.lease(
            &self.database,
            file,
            &self.faults,
            || {
                let connection = Connection::open(&self.database).map_err(ExecError::Sql)?;
                let name = CONNECTION.fetch_add(1, Ordering::SeqCst);
                connection
                    .execute_batch(&format!("CREATE TEMP TABLE conn_{name}(x)"))
                    .map_err(ExecError::Sql)?;
                Ok(connection)
            },
            roll_back,
        )
    }

    /// Connections the shelf holds.
    fn shelved(&self) -> usize {
        self.shelves.shelved(&self.database)
    }
}

/// The generation of the file `connection` reads.
fn generation(connection: &Connection) -> Result<u64, SimError> {
    let read: i64 = connection.query_row("SELECT n FROM gen", [], |row| row.get(0))?;
    Ok(u64::try_from(read)?)
}

/// The name this connection was given when it opened.
fn named(connection: &Connection) -> Result<String, rusqlite::Error> {
    connection.query_row(
        "SELECT name FROM temp.sqlite_master WHERE name LIKE 'conn_%'",
        [],
        |row| row.get(0),
    )
}

/// A store removed and made again while a ledger still holds the old file's connection: the
/// holder keeps its connection, the new file's lease is a connection of its own, the old
/// connection never reaches a later caller when its holder lets go, and the shelf holds only
/// the new file's.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_a_held_connection_of_a_replaced_store_never_returns_to_the_shelf() -> TestResult
{
    let store = Store::new("pool-held-old")?;
    let old = store.lease()?;
    assert_eq!(generation(&old)?, 1);
    let old_name = named(&old)?;
    assert_eq!(store.replace()?, 2);
    let new_name = {
        let new = store.lease()?;
        assert_eq!(generation(&new)?, 2, "the old file served the new store");
        assert_ne!(named(&new)?, old_name, "the held connection served twice");
        named(&new)?
    };
    assert_eq!(generation(&old)?, 1, "the holder lost its own file");
    drop(old);
    assert_eq!(
        store.shelved(),
        1,
        "the old connection joined the new file's shelf"
    );
    let again = store.lease()?;
    assert_eq!(named(&again)?, new_name, "the new file lost its connection");
    assert_eq!(generation(&again)?, 2);
    Ok(())
}

/// Leases kept and let go in a seeded order, each time one more store replaced or a transaction
/// left open: a lease is always on the newest store, never shares a connection with another held
/// lease, always comes back with no transaction open, and the shelf stays within its bound.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_seeded_churn_serves_only_the_newest_store_one_caller_each() -> TestResult {
    for seed in [1_u64, 9, 0x0965_0910, 0xC0FF_EE11, 0xDEAD_BEEF] {
        let mut rng = Seeded::from_seed(seed);
        let store = Store::new("pool-churn")?;
        let mut held: Vec<Lease> = Vec::new();
        let mut newest = 1_u64;
        for step in 0..400 {
            match rng.index(10)? {
                0..=3 => {
                    let lease = store.lease()?;
                    assert_eq!(
                        generation(&lease)?,
                        newest,
                        "seed {seed:#x} step {step}: a lease served a replaced store"
                    );
                    assert!(
                        lease.is_autocommit(),
                        "seed {seed:#x} step {step}: a transaction was left open"
                    );
                    let name = named(&lease)?;
                    for other in &held {
                        assert_ne!(
                            named(other)?,
                            name,
                            "seed {seed:#x} step {step}: one connection served two callers"
                        );
                    }
                    held.push(lease);
                }
                4..=6 if !held.is_empty() => {
                    let at = rng.index(held.len())?;
                    let lease = held.swap_remove(at);
                    if rng.index(3)? == 0 {
                        lease.execute_batch("BEGIN")?;
                    }
                    drop(lease);
                }
                7 => newest = store.replace()?,
                _ => {}
            }
            assert!(
                store.shelved() <= PER_STORE,
                "seed {seed:#x} step {step}: {} on the shelf",
                store.shelved()
            );
        }
    }
    Ok(())
}

/// Threads lease while another thread keeps putting new stores in place: a thread that read the
/// newest published generation before it leased is never served a connection on an older one,
/// whatever the interleaving.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_threads_never_see_a_store_older_than_the_one_published_before_them() -> TestResult
{
    /// Threads that lease.
    const THREADS: usize = 16;
    /// Leases each thread makes.
    const LEASES: usize = 60;
    /// Replacements the writer makes.
    const REPLACEMENTS: usize = 40;
    let store = Store::new("pool-replace-threads")?;
    let gate = std::sync::Barrier::new(THREADS.saturating_add(1));
    std::thread::scope(|scope| -> Result<(), String> {
        let writer = {
            let (gate, store) = (&gate, &store);
            scope.spawn(move || -> Result<(), String> {
                gate.wait();
                for _ in 0..REPLACEMENTS {
                    store.replace().map_err(|cause| cause.to_string())?;
                }
                Ok(())
            })
        };
        let readers: Vec<_> = (0..THREADS)
            .map(|thread| {
                let (gate, store) = (&gate, &store);
                scope.spawn(move || -> Result<(), String> {
                    gate.wait();
                    for lease in 0..LEASES {
                        let floor = store.published.load(Ordering::SeqCst);
                        let held = store
                            .lease()
                            .map_err(|cause| format!("thread {thread} lease {lease}: {cause}"))?;
                        let read = generation(&held)
                            .map_err(|cause| format!("thread {thread} lease {lease}: {cause}"))?;
                        if read < floor {
                            return Err(format!(
                                "thread {thread} lease {lease}: generation {read} served after {floor} was published"
                            ));
                        }
                    }
                    Ok(())
                })
            })
            .collect();
        writer
            .join()
            .map_err(|panic| format!("the writer panicked: {panic:?}"))??;
        for reader in readers {
            reader
                .join()
                .map_err(|panic| format!("a reader panicked: {panic:?}"))??;
        }
        Ok(())
    })?;
    assert!(store.shelved() <= PER_STORE, "the shelf holds its bound");
    Ok(())
}

/// A store whose `open` fails leaves nothing on its shelf and no shelf behind, and the next
/// lease opens and serves.
#[test]
fn sim_ledger_pool_a_failed_open_leaves_no_shelf_and_the_next_lease_serves() -> TestResult {
    let store = Store::new("pool-failed-open")?;
    let file = FileId::at(&store.database)?.0;
    for _ in 0..3 {
        let refused = store.shelves.lease(
            &store.database,
            file,
            &store.faults,
            || Err(ExecError::KeyStore(std::io::Error::other("no open"))),
            roll_back,
        );
        assert!(
            matches!(refused, Err(ExecError::KeyStore(_))),
            "the open's own error comes back: {:?}",
            refused.as_ref().err()
        );
        assert_eq!(store.shelved(), 0, "a refused open was shelved");
        assert_eq!(store.shelves.stores(), 0, "a refused open made a shelf");
    }
    let served = store.lease()?;
    assert_eq!(generation(&served)?, 1);
    drop(served);
    assert_eq!(store.shelved(), 1);
    Ok(())
}

/// Every one of the stores that may keep a shelf has all its connections held, and one more
/// store asks: it is served at once and never shelved, the shelves stay at their bound, and once
/// a store lets go its shelf is the next store's.
#[test]
fn sim_ledger_pool_a_store_past_the_bound_is_served_unshelved_while_all_are_held() -> TestResult {
    let stores = (0..STORES.saturating_add(1))
        .map(|number| Store::new(&format!("pool-many-{number}")))
        .collect::<Result<Vec<_>, _>>()?;
    // One owner's shelves serve every store.
    let shelves = Shelves::default();
    let lease_on = |store: &Store| -> Result<Lease, ExecError> {
        let file = FileId::at(&store.database).map_err(ExecError::KeyStore)?.0;
        shelves.lease(
            &store.database,
            file,
            &store.faults,
            || Connection::open(&store.database).map_err(ExecError::Sql),
            roll_back,
        )
    };
    let mut held = Vec::new();
    for store in stores.iter().take(STORES) {
        held.push(lease_on(store)?);
    }
    assert_eq!(shelves.stores(), STORES, "every store has its shelf");
    let extra = stores.last().ok_or(SimError::Missing("a store"))?;
    let served = lease_on(extra)?;
    assert_eq!(generation(&served)?, 1, "the extra store was served");
    assert_eq!(shelves.stores(), STORES, "a shelf past the bound was made");
    assert_eq!(shelves.shelved(&extra.database), 0, "the extra was shelved");
    drop(served);
    let idle = stores
        .get(STORES.saturating_sub(1))
        .ok_or(SimError::Missing("a store"))?;
    held.truncate(STORES.saturating_sub(1));
    let next = lease_on(extra)?;
    assert_eq!(generation(&next)?, 1);
    assert_eq!(
        shelves.stores(),
        STORES,
        "the idle shelf made room and the bound held"
    );
    assert_eq!(shelves.shelved(&extra.database), 1, "the extra got a shelf");
    assert_eq!(shelves.shelved(&idle.database), 0, "the idle shelf stayed");
    Ok(())
}

/// A store that refuses to roll back what dropped ledgers left open: each refused connection
/// leaves the shelf with one event naming the store and the refusal, the lease is served all the
/// same with no transaction open, and a store that rolls back reports nothing (larry#1053).
#[test]
fn sim_ledger_pool_a_refused_rollback_is_reported_once_and_the_next_lease_serves() -> TestResult {
    for (seed, idle) in [
        (1_u64, false),
        (9, true),
        (0x1053, false),
        (0xDEAD_BEEF, true),
    ] {
        let mut rng = Seeded::from_seed(seed);
        let store = Store::new("pool-refused-rollback")?;
        let wedged = rng.index(4)?.saturating_add(1);
        let mut held = Vec::new();
        for _ in 0..wedged {
            let lease = store.lease()?;
            lease.execute_batch("BEGIN")?;
            held.push(lease);
        }
        let clean = if idle {
            let lease = store.lease()?;
            let name = named(&lease)?;
            held.push(lease);
            Some(name)
        } else {
            None
        };
        let mut left = Vec::new();
        for lease in held.iter().take(wedged) {
            left.push(named(lease)?);
        }
        drop(held);
        let file = FileId::at(&store.database)?.0;
        let served = store.shelves.lease(
            &store.database,
            file,
            &store.faults,
            || {
                let connection = Connection::open(&store.database).map_err(ExecError::Sql)?;
                connection
                    .execute_batch("CREATE TEMP TABLE conn_fresh(x)")
                    .map_err(ExecError::Sql)?;
                Ok(connection)
            },
            |_| Err(rusqlite::Error::InvalidQuery),
        )?;
        assert!(
            served.is_autocommit(),
            "seed {seed:#x}: a write was left open"
        );
        assert_eq!(generation(&served)?, 1, "seed {seed:#x}: the lease reads");
        let name = named(&served)?;
        assert!(!left.contains(&name), "seed {seed:#x}: {name} was refused");
        assert_eq!(name, clean.unwrap_or_else(|| String::from("conn_fresh")));
        assert_eq!(store.shelved(), 1, "seed {seed:#x}: a refused one stayed");
        let refusal = Fault::RollbackRefused {
            store: store.database.clone(),
            refused: rusqlite::Error::InvalidQuery.to_string(),
        };
        assert_eq!(
            store.seen.faults()?,
            vec![refusal; wedged],
            "seed {seed:#x}: one event for each refused rollback"
        );
        drop(served);
        let after = store.lease()?;
        after.execute_batch("BEGIN")?;
        drop(after);
        assert!(store.lease()?.is_autocommit());
        assert_eq!(store.seen.faults()?.len(), wedged, "a rollback that worked");
    }
    Ok(())
}

/// The event an operator reads for a refused rollback names the store and the refusal.
#[test]
fn a_refused_rollback_reads_as_one_operator_line() -> TestResult {
    let store = Store::new("pool-rollback-line")?;
    store.faults.emit(Fault::RollbackRefused {
        store: PathBuf::from("/state/executor.db"),
        refused: String::from("disk I/O error"),
    });
    let events = store.seen.events()?;
    let line = events.first().ok_or(SimError::Missing("an event"))?.json();
    assert_eq!(
        line,
        lgwks_std::json::json!({
            "ledger": "rollback_refused",
            "entry": "/state/executor.db",
            "refused": "disk I/O error",
            "state": format!("{}", store.dir.display()),
        })
    );
    Ok(())
}
