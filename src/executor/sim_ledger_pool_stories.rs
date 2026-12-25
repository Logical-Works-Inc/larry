//! The shelves met by what an operator does to a running host's state directory, told at the
//! ledger's door (`Ledger::open_shelved`, the one way a request reaches its store): a backup
//! restored by rename, by a copy over the file, a state link repointed, a store written over with
//! junk, one path spelled twenty ways, and a ledger dropped in the middle of a write
//! (larry#910, larry#965, larry#1045). The oracle is what each key list reads and what the file
//! system holds, never the pool's own counts alone. Sources: SQLite "Write-Ahead Logging" (a WAL
//! database is the file and its log together, and a connection holds both open), "File Locking
//! And Concurrency In SQLite" (a reserved lock blocks every other writer), CWE-672 (use of a
//! resource after expiration or release), CWE-367 (time of check to time of use), CWE-770.

use std::error::Error;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
use lgwks_std::seeded::Seeded;

#[cfg(unix)]
use super::super::super::pool::{PER_STORE, STORES};
use super::super::super::{Ledger, Shelves};
use crate::executor::sim_tree::scratch;
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// A key digest: 64 hex characters.
fn digest() -> String {
    "ab".repeat(32)
}

/// A state directory at `path` holding a key for each of `tenants`, made whole and closed, so no
/// log of it is left beside it.
fn make(path: &Path, tenants: &[&str]) -> Result<(), SimError> {
    let ledger = Ledger::open(path)?;
    for tenant in tenants {
        ledger.set_tenant_key(tenant, &digest(), 64)?;
    }
    Ok(())
}

/// The tenants holding a key in `ledger`'s store, in name order.
fn keys(ledger: &Ledger) -> Result<Vec<String>, SimError> {
    Ok(ledger
        .tenant_keys(64)?
        .into_iter()
        .map(|(tenant, _)| tenant)
        .collect())
}

/// Every plain file of `from` copied into `to`: a backup of a store nobody has open.
#[cfg(unix)]
fn copy_files(from: &Path, to: &Path) -> Result<(), SimError> {
    crate::private::make_tree(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            std::fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// The write-ahead log and its index beside the store in `state`, removed when they are there.
#[cfg(unix)]
fn remove_logs(state: &Path) -> Result<(), SimError> {
    for name in ["executor.db-wal", "executor.db-shm"] {
        match std::fs::remove_file(state.join(name)) {
            Ok(()) => {}
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => {}
            Err(cause) => return Err(cause.into()),
        }
    }
    Ok(())
}

/// The permission bits of `path`.
#[cfg(unix)]
fn mode(path: &Path) -> Result<u32, SimError> {
    Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
}

/// Restores yesterday's backup by renaming directories while a lease of today's store is in
/// flight: every lease after it reads yesterday's keys, so a key issued since is revoked; the
/// holder keeps its own file and its own keys; the shelf holds only the restored store's
/// connection; a backup that was world-readable is narrowed; and today's store is kept aside whole.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_a_restore_by_rename_revokes_a_key_for_every_new_lease() -> TestResult {
    // Story: a stolen key is revoked by restoring last night's backup while a request is in flight.
    let root = scratch("pool-restore-rename")?;
    let state = root.join("state");
    let backup = root.join("backup");
    let aside = root.join("state-today");
    let database = state.join("executor.db");
    make(&state, &["acme"])?;
    copy_files(&state, &backup)?;
    std::fs::set_permissions(
        backup.join("executor.db"),
        std::fs::Permissions::from_mode(0o644),
    )?;
    let shelves = Shelves::default();
    {
        let today = Ledger::open_shelved(&shelves, &state)?;
        assert!(today.set_tenant_key("mallory", &digest(), 64)?);
    }
    let in_flight = Ledger::open_shelved(&shelves, &state)?;
    let busy = Ledger::open_shelved(&shelves, &state)?;
    assert_eq!(keys(&busy)?, ["acme", "mallory"], "today's store");
    assert_eq!(shelves.shelved(&database), 2);

    std::fs::rename(&state, &aside)?;
    std::fs::rename(&backup, &state)?;

    let restored = Ledger::open_shelved(&shelves, &state)?;
    assert_eq!(keys(&restored)?, ["acme"], "the revoked key was served");
    assert_eq!(
        mode(&database)?,
        0o600,
        "the restored store was left readable by others"
    );
    assert_eq!(
        keys(&in_flight)?,
        ["acme", "mallory"],
        "the holder lost its own file"
    );
    drop(in_flight);
    drop(busy);
    assert_eq!(
        shelves.shelved(&database),
        1,
        "an old connection was shelved"
    );
    drop(restored);
    let again = Ledger::open_shelved(&shelves, &state)?;
    assert_eq!(keys(&again)?, ["acme"], "an old connection was served");
    assert_eq!(shelves.shelved(&database), 1);
    assert_eq!(shelves.stores(), 1);
    drop(again);
    assert_eq!(
        keys(&Ledger::open(&aside)?)?,
        ["acme", "mallory"],
        "today's store was changed by the restore"
    );
    Ok(())
}

/// A state link repointed between two stores, atomically, again and again: each lease reads the
/// store the link names at that moment, a write lands in that store and no other, and the shelf
/// never holds more than the one connection.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_a_state_link_repointed_is_followed_and_never_mixes_two_stores() -> TestResult {
    // Story: a deploy script flips the `state` symlink between blue and green under a running host.
    let root = scratch("pool-link")?;
    let (blue, green) = (root.join("blue"), root.join("green"));
    make(&blue, &["blue"])?;
    make(&green, &["green"])?;
    let link = root.join("state");
    symlink(&blue, &link)?;
    let database = link.join("executor.db");
    let shelves = Shelves::default();
    for round in 0..10_u32 {
        let (target, name, other) = match round % 2 {
            0 => (&blue, "blue", &green),
            _ => (&green, "green", &blue),
        };
        let next = root.join("state.next");
        symlink(target, &next)?;
        std::fs::rename(&next, &link)?;
        let ledger = Ledger::open_shelved(&shelves, &link)?;
        let written = format!("{name}-{round}");
        assert!(ledger.set_tenant_key(&written, &digest(), 64)?);
        let read = keys(&ledger)?;
        assert!(
            read.iter().all(|tenant| tenant.starts_with(name)),
            "round {round}: the link names {name} and {read:?} was read"
        );
        drop(ledger);
        assert_eq!(shelves.shelved(&database), 1, "round {round}");
        let beside = keys(&Ledger::open(other)?)?;
        assert!(
            beside.iter().all(|tenant| !tenant.starts_with(name)),
            "round {round}: a write meant for {name} landed in the other store: {beside:?}"
        );
    }
    Ok(())
}

/// Sixteen threads open the store through a state link while another flips the link to one store
/// after another, each made before the run: a thread that read the newest flipped generation
/// before it opened is never served an older one, and a held lease reads its own to the end.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_threads_through_a_flipping_link_never_read_a_store_older_than_the_flip()
-> TestResult {
    // Story: a hundred copies of an agent open the store while a deploy flips blue and green.
    const THREADS: usize = 16;
    const OPENS: usize = 24;
    const FLIPS: u64 = 24;
    let root = scratch("pool-flip-threads")?;
    for generation in 0..=FLIPS {
        make(
            &root.join(format!("g{generation}")),
            &[&format!("g{generation}")],
        )?;
    }
    let link = root.join("state");
    symlink(root.join("g0"), &link)?;
    let published = std::sync::atomic::AtomicU64::new(0);
    let shelves = Shelves::default();
    let gate = std::sync::Barrier::new(THREADS.saturating_add(1));
    std::thread::scope(|scope| -> Result<(), String> {
        let flipper = {
            let (gate, published, root, link) = (&gate, &published, &root, &link);
            scope.spawn(move || -> Result<(), String> {
                gate.wait();
                for generation in 1..=FLIPS {
                    let next = root.join("state.next");
                    symlink(root.join(format!("g{generation}")), &next)
                        .and_then(|()| std::fs::rename(&next, link))
                        .map_err(|cause| cause.to_string())?;
                    published.store(generation, std::sync::atomic::Ordering::SeqCst);
                }
                Ok(())
            })
        };
        let readers: Vec<_> = (0..THREADS)
            .map(|thread| {
                let (gate, published, shelves, link) = (&gate, &published, &shelves, &link);
                scope.spawn(move || -> Result<(), String> {
                    gate.wait();
                    for open in 0..OPENS {
                        let floor = published.load(std::sync::atomic::Ordering::SeqCst);
                        let ledger = Ledger::open_shelved(shelves, link)
                            .map_err(|cause| format!("thread {thread} open {open}: {cause}"))?;
                        let read = keys(&ledger)
                            .map_err(|cause| format!("thread {thread} open {open}: {cause}"))?;
                        let Some(digits) = read.first().and_then(|name| name.strip_prefix('g'))
                        else {
                            return Err(format!("thread {thread} open {open}: read {read:?}"));
                        };
                        let number = digits
                            .parse::<u64>()
                            .map_err(|cause| format!("thread {thread} open {open}: {cause}"))?;
                        if number < floor || read.len() != 1 {
                            return Err(format!(
                                "thread {thread} open {open}: read {read:?} after generation {floor} was flipped in"
                            ));
                        }
                    }
                    Ok(())
                })
            })
            .collect();
        flipper
            .join()
            .map_err(|panic| format!("the flipper panicked: {panic:?}"))??;
        for reader in readers {
            reader
                .join()
                .map_err(|panic| format!("a reader panicked: {panic:?}"))??;
        }
        Ok(())
    })?;
    let database = link.join("executor.db");
    assert!(shelves.shelved(&database) <= PER_STORE);
    Ok(())
}

/// One store reached by twenty spellings of its path, more than the shelves keep: the shelves stay
/// at their bound, and once the store is replaced every spelling reads the new store, those whose
/// shelf was kept and those whose shelf was long gone alike.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_every_spelling_of_a_path_reads_the_store_that_replaced_it() -> TestResult {
    // Story: three scripts and a cron job each name the state directory differently.
    let root = scratch("pool-spellings")?;
    std::fs::create_dir_all(root.join("detour"))?;
    let state = root.join("state");
    make(&state, &["gen1"])?;
    let spelled: Vec<_> = (0..20_usize)
        .map(|loops| {
            let mut path = root.to_path_buf();
            for _ in 0..loops {
                path.push("detour");
                path.push("..");
            }
            path.push("state");
            path
        })
        .collect();
    let shelves = Shelves::default();
    for (number, path) in spelled.iter().enumerate() {
        let ledger = Ledger::open_shelved(&shelves, path)?;
        assert_eq!(keys(&ledger)?, ["gen1"], "spelling {number}");
        assert!(
            shelves.stores() <= STORES,
            "spelling {number}: {} shelves",
            shelves.stores()
        );
    }
    make(&root.join("stage"), &["gen2"])?;
    std::fs::rename(&state, root.join("state-gen1"))?;
    std::fs::rename(root.join("stage"), &state)?;
    for (number, path) in spelled.iter().enumerate().rev() {
        let ledger = Ledger::open_shelved(&shelves, path)?;
        assert_eq!(
            keys(&ledger)?,
            ["gen2"],
            "spelling {number} served the replaced store"
        );
    }
    assert!(shelves.stores() <= STORES);
    Ok(())
}

/// A state directory swapped for another store at seeded moments while leases come and go: every
/// lease reads the newest store, every holder keeps the store it was handed, and the shelf holds
/// as many connections as the most leases ever held at once on the newest store (no more than its
/// bound) so a connection that sits idle is always reused before another is opened.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_churn_with_restores_keeps_the_shelf_at_the_peak_of_the_newest_store()
-> TestResult {
    // Story: an agent runs a hundred copies while the operator restores a backup now and then.
    const STEPS: usize = 260;
    for (seed, restores) in [
        (0x1045_0910_u64, true),
        (0x1045_0965, true),
        (0x1045_0001, false),
    ] {
        let root = scratch("pool-churn-restore")?;
        let state = root.join("state");
        make(&state, &["gen1"])?;
        let database = state.join("executor.db");
        let shelves = Shelves::default();
        let mut rng = Seeded::from_seed(seed);
        let mut held: Vec<(u64, Ledger)> = Vec::new();
        let (mut newest, mut here, mut peak, mut stale) = (1_u64, 0_usize, 0_usize, false);
        let mut deepest = 0_usize;
        for step in 0..STEPS {
            let story = format!("seed {seed:#x} step {step}");
            match rng.index(12)? {
                0..=5 => {
                    let ledger = Ledger::open_shelved(&shelves, &state)?;
                    assert_eq!(
                        keys(&ledger)?,
                        [format!("gen{newest}")],
                        "{story}: a lease served a replaced store"
                    );
                    assert!(
                        ledger.conn.is_autocommit(),
                        "{story}: a transaction was left open"
                    );
                    held.push((newest, ledger));
                    (stale, here) = (false, here.saturating_add(1));
                    peak = peak.max(here);
                    deepest = deepest.max(here);
                }
                6..=8 if !held.is_empty() => {
                    let at = rng.index(held.len())?;
                    let (generation, ledger) = held.swap_remove(at);
                    assert_eq!(
                        keys(&ledger)?,
                        [format!("gen{generation}")],
                        "{story}: a holder lost its own store"
                    );
                    if generation == newest {
                        here = here.saturating_sub(1);
                    }
                }
                9 if restores => {
                    newest = newest.saturating_add(1);
                    let staged = root.join(format!("stage-{newest}"));
                    make(&staged, &[&format!("gen{newest}")])?;
                    std::fs::rename(&state, root.join(format!("old-{newest}")))?;
                    std::fs::rename(&staged, &state)?;
                    (stale, here, peak) = (true, 0, 0);
                }
                _ => {}
            }
            if !stale {
                assert_eq!(
                    shelves.shelved(&database),
                    peak.min(PER_STORE),
                    "{story}: the shelf is not the peak of the newest store"
                );
            }
        }
        if !restores {
            assert!(
                deepest > PER_STORE,
                "seed {seed:#x}: the run never held more than the shelf keeps"
            );
        }
    }
    Ok(())
}

/// Four ledgers are held at once and any one of them is dropped in the middle of a write, holding
/// the store's write lock; once all four are back, every later open and write must go through,
/// whichever connection each is handed. A connection that sits idle on the shelf may not keep
/// every other writer out.
#[test]
fn sim_ledger_pool_a_ledger_dropped_in_a_write_never_locks_the_store_for_the_rest() -> TestResult {
    // Story: a request thread dies between `BEGIN IMMEDIATE` and its commit, and the host runs on.
    let mut wedged = Vec::new();
    for dirty in 0..4_usize {
        let root = scratch("pool-write-lock")?;
        let state = root.join("state");
        make(&state, &["acme"])?;
        let shelves = Shelves::default();
        let held = (0..4)
            .map(|_| Ledger::open_shelved(&shelves, &state))
            .collect::<Result<Vec<_>, _>>()?;
        // A wedge shows in milliseconds, not in the sixty seconds the store waits for a lock.
        for ledger in &held {
            ledger.conn.busy_timeout(Duration::from_millis(25))?;
        }
        held.get(dirty)
            .ok_or(SimError::Missing("a held ledger"))?
            .conn
            .execute_batch("BEGIN IMMEDIATE")?;
        drop(held);
        let mut landed = 0_usize;
        for turn in 0..8 {
            let written = Ledger::open_shelved(&shelves, &state)
                .and_then(|ledger| ledger.set_tenant_key(&format!("t{turn}"), &digest(), 64));
            match written {
                Ok(true) => landed = landed.saturating_add(1),
                Ok(false) => wedged.push(format!("slot {dirty}: write {turn} landed nowhere")),
                Err(cause) => wedged.push(format!("slot {dirty}: write {turn} failed: {cause}")),
            }
        }
        let reader = Ledger::open_shelved(&shelves, &state);
        let held_keys = match reader {
            Ok(ledger) => keys(&ledger)?.len(),
            Err(cause) => {
                wedged.push(format!("slot {dirty}: the final read failed: {cause}"));
                continue;
            }
        };
        assert_eq!(
            held_keys,
            landed.saturating_add(1),
            "slot {dirty}: the keys held are acme and the writes that landed"
        );
    }
    assert!(
        wedged.is_empty(),
        "a ledger dropped in a write locked the store for the rest: {wedged:#?}"
    );
    Ok(())
}

/// A web page saved as `executor.db` is renamed over the store: no lease may be served from the
/// store that was there, every lease is refused while the junk stands, and once a real backup is
/// renamed over it the next lease reads the backup.
#[cfg(unix)]
#[test]
fn sim_ledger_pool_junk_renamed_over_the_store_is_refused_and_a_backup_after_it_is_served()
-> TestResult {
    // Story: the download of the backup was an HTML error page, and nobody opened it.
    let root = scratch("pool-junk")?;
    let state = root.join("state");
    make(&state, &["acme"])?;
    let shelves = Shelves::default();
    {
        let today = Ledger::open_shelved(&shelves, &state)?;
        assert!(today.set_tenant_key("mallory", &digest(), 64)?);
    }
    std::fs::write(
        root.join("page.html"),
        "<html>404 not found</html>".repeat(400),
    )?;
    std::fs::rename(root.join("page.html"), state.join("executor.db"))?;
    for turn in 0..3 {
        let refused = Ledger::open_shelved(&shelves, &state);
        assert!(
            refused.is_err(),
            "open {turn}: a store that is a web page was served"
        );
    }
    remove_logs(&state)?;
    make(&root.join("backup"), &["acme"])?;
    std::fs::rename(
        root.join("backup").join("executor.db"),
        state.join("executor.db"),
    )?;
    let restored = Ledger::open_shelved(&shelves, &state)?;
    assert_eq!(keys(&restored)?, ["acme"], "the restore was not served");
    Ok(())
}
