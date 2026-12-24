//! The store put back to an older copy, the supported way and the ways SQLite warns against
//! (larry#1052, ADR 0269). The oracle is the backup's own key list: after a copy lands on the
//! store, each later open, on a running host's shelf or after a restart, reads exactly those
//! keys or is refused. The other half is as hard: nothing larry does itself, a checkpoint, a
//! kill in the middle of one, or keys changed by many processes at once, is ever refused.
//! Sources: SQLite "How To Corrupt An SQLite Database File" (1.2 to 1.4), "Write-Ahead
//! Logging" (checkpoints, crash recovery), CWE-672, CWE-367.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::seeded::Seeded;

use super::super::epochs::{EPOCH_VERSION, Epoch, known, probe};
use super::super::{Ledger, Shelves};
use super::{RestoreError, restore_store};
use crate::executor::ExecError;
use crate::executor::sim_tree::scratch;
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The store's bytes on one page, as SQLite writes a new database.
const PAGE: usize = 4_096;

/// Keys the lists here are read up to.
const LIMIT: u32 = 256;

/// A key digest that spells `number`.
fn digest(number: usize) -> String {
    format!("{number:064x}")
}

/// Issues `tenant` the key `number` in `ledger`.
fn issue(ledger: &Ledger, tenant: &str, number: usize) -> Result<(), SimError> {
    assert!(
        ledger.set_tenant_key(tenant, &digest(number), LIMIT)?,
        "{tenant} is under the cap"
    );
    Ok(())
}

/// The keys `ledger` reads.
fn keys(ledger: &Ledger) -> Result<Vec<(String, String)>, SimError> {
    Ok(ledger.tenant_keys(LIMIT)?)
}

/// The tenants among them.
fn tenants(ledger: &Ledger) -> Result<Vec<String>, SimError> {
    Ok(keys(ledger)?
        .into_iter()
        .map(|(tenant, _)| tenant)
        .collect())
}

/// `larry restore backup` over `state`.
fn restore(state: &Path, backup: &Path) -> Result<std::path::PathBuf, ExecError> {
    let named = state.display().to_string();
    restore_store(
        |name| (name == "LARRY_STATE_DIR").then(|| named.clone()),
        backup,
    )
}

/// The store and its log in `from`, as a `kill -9` leaves them, copied to a new `to`. The index
/// is left out: SQLite makes it again from the log, as it does after a restart of the machine.
fn image(from: &Path, to: &Path) -> Result<(), SimError> {
    std::fs::create_dir_all(to)?;
    for name in ["executor.db", "executor.db-wal"] {
        if from.join(name).exists() {
            std::fs::copy(from.join(name), to.join(name))?;
        }
    }
    Ok(())
}

/// Whether `opened` was refused as written over in place.
fn overwritten(opened: &Result<Ledger, ExecError>) -> bool {
    matches!(opened, Err(ExecError::StoreOverwritten { .. }))
}

/// Makes `database` a store of the version before the key epochs.
fn before_the_epochs(database: &Path) -> Result<(), SimError> {
    Connection::open(database)?.execute_batch(&format!(
        "DROP TABLE key_epochs; PRAGMA application_id = 0; PRAGMA user_version = {}",
        EPOCH_VERSION.saturating_sub(1)
    ))?;
    Ok(())
}

/// Writes one run row's worth of pages that hold no key, so the log and the file grow.
fn fill(ledger: &Ledger, number: usize, bytes: usize) -> Result<(), SimError> {
    ledger
        .conn
        .execute_batch("CREATE TABLE IF NOT EXISTS filler(n INTEGER, b BLOB)")?;
    ledger.conn.execute(
        "INSERT INTO filler VALUES (?1, zeroblob(?2))",
        [i64::try_from(number)?, i64::try_from(bytes)?],
    )?;
    Ok(())
}

/// A backup copied over the live store's file, with its logs left or removed first: the shelf's
/// next lease and a restarted host are refused, naming the store and the command, the refusal
/// changes neither, and the supported restore of the same backup then serves its keys alone.
fn copied_over(clear_logs: bool) -> TestResult {
    let root = scratch("restore-copied-over")?;
    let state = root.join("state");
    let backup = root.join("backup.db");
    issue(&Ledger::open(&state)?, "acme", 1)?;
    std::fs::copy(state.join("executor.db"), &backup)?;
    let shelves = Shelves::default();
    issue(&Ledger::open_shelved(&shelves, &state)?, "mallory", 2)?;
    assert_eq!(
        tenants(&Ledger::open_shelved(&shelves, &state)?)?,
        ["acme", "mallory"],
        "both tenants are in the live store"
    );
    if clear_logs {
        super::remove_beside(&state.join("executor.db"))?;
    }
    std::fs::copy(&backup, state.join("executor.db"))?;
    for turn in 0..3 {
        let next = Ledger::open_shelved(&shelves, &state);
        assert!(
            overwritten(&next),
            "clear {clear_logs} lease {turn} was served"
        );
        let said = next.map(drop).map_err(|refused| refused.to_string());
        assert!(
            said.as_ref()
                .is_err_and(|text| text.contains("larry restore <backup>")),
            "the refusal names the way out: {said:?}"
        );
    }
    // The host dies with nothing closed, and another starts.
    let restarted = root.join("restarted");
    image(&state, &restarted)?;
    for turn in 0..3 {
        match Ledger::open(&restarted) {
            Ok(ledger) => {
                assert!(
                    clear_logs,
                    "start {turn}: the old log was read over the copy"
                );
                assert_eq!(tenants(&ledger)?, ["acme"], "start {turn}");
            }
            refused => assert!(overwritten(&refused) && !clear_logs, "start {turn}"),
        }
    }
    assert!(
        matches!(
            restore(&state, &backup),
            Err(ExecError::Restore(RestoreError::InUse))
        ),
        "a restore ran beside an open store"
    );
    drop(shelves);
    if !clear_logs {
        // The refused connections closed without folding the old log into the copy.
        assert!(overwritten(&Ledger::open(&state)), "a stop hid the copy");
    }
    restore(&state, &backup)?;
    assert_eq!(
        tenants(&Ledger::open(&state)?)?,
        ["acme"],
        "clear {clear_logs}"
    );
    Ok(())
}

/// The backup is copied over the store with its write-ahead log left where it was.
#[test]
fn sim_ledger_pool_a_backup_copied_over_the_file_in_place_is_refused_until_it_is_restored()
-> TestResult {
    // Story: an operator revokes a stolen key by `cp`-ing last night's backup over executor.db.
    copied_over(false)
}

/// The backup is copied over the store after its log files are removed, the careful way.
#[test]
fn sim_ledger_pool_a_backup_copied_over_a_store_cleared_of_its_logs_is_refused_until_it_is_restored()
-> TestResult {
    // Story: the careful operator removes the -wal and -shm first, then copies, and the host serves on.
    copied_over(true)
}

/// What the opens after a copy did.
#[derive(Debug, Default)]
struct Tally {
    /// Refused, whatever the cause.
    refused: usize,
    /// Refused as written over.
    typed: usize,
    /// Served.
    read: usize,
}

impl Tally {
    /// Counts `opened`, which reads the keys `held` or is refused.
    fn sees(
        &mut self,
        story: &str,
        held: &[(String, String)],
        opened: Result<Ledger, ExecError>,
    ) -> Result<(), SimError> {
        match opened {
            Ok(ledger) => {
                assert_eq!(keys(&ledger)?, held, "{story}");
                self.read = self.read.saturating_add(1);
            }
            // Pages of the old log over the copy can also read as damage: refused too.
            other => {
                self.refused = self.refused.saturating_add(1);
                self.typed = self.typed.saturating_add(usize::from(overwritten(&other)));
            }
        }
        Ok(())
    }
}

/// Seeded lives of one store on a shelf: keys issued, rotated and revoked, pages written,
/// checkpoints of each kind, leases held across them, and the host killed and started again.
/// No open of its own store is ever refused and every one reads the model's keys. Then a
/// backup taken at a seeded moment is copied over the file, or renamed over it with the log
/// left behind: every later open reads that backup's keys or is refused.
#[test]
fn sim_restore_no_life_of_a_store_is_refused_and_no_copy_over_it_serves_a_key_it_lacks()
-> TestResult {
    let mut tally = Tally::default();
    for seed in 0..64_u64 {
        let mut rng = Seeded::from_seed(0x1052_0000 | seed);
        let root = scratch("restore-lives")?;
        let mut state = root.join("state-0");
        let mut shelves = Shelves::default();
        let mut model = std::collections::BTreeMap::new();
        let mut backups = Vec::new();
        for step in 0..40_usize {
            let story = format!("seed {seed} step {step}");
            let ledger = Ledger::open_shelved(&shelves, &state)
                .map_err(|cause| format!("{story}: larry's own store was refused: {cause}"))?;
            let tenant = format!("t{}", rng.index(5)?);
            match rng.index(9)? {
                0..=2 => {
                    issue(&ledger, &tenant, step)?;
                    model.insert(tenant, digest(step));
                }
                3 => {
                    let held = model.remove(&tenant).is_some();
                    assert_eq!(ledger.remove_tenant_key(&tenant)?, held, "{story}");
                }
                4 => fill(&ledger, step, rng.index(64 * PAGE)?)?,
                5 => {
                    let kind = ["PASSIVE", "FULL", "RESTART", "TRUNCATE"]
                        .get(rng.index(4)?)
                        .ok_or(SimError::Missing("a checkpoint"))?;
                    let run = format!("PRAGMA wal_checkpoint({kind})");
                    ledger.conn.query_row(&run, [], |_| Ok(()))?;
                }
                6 => {
                    // A second lease, so more than one connection has seen the store.
                    let beside = Ledger::open_shelved(&shelves, &state)?;
                    fill(&beside, step, 10)?;
                }
                7 => {
                    let killed = root.join(format!("state-{}", step.saturating_add(1)));
                    image(&state, &killed)?;
                    drop(ledger);
                    shelves = Shelves::default();
                    state = killed;
                    continue;
                }
                _ => {
                    let file = root.join(format!("backup-{step}.db"));
                    ledger
                        .conn
                        .execute("VACUUM INTO ?1", [file.display().to_string()])?;
                    // As a copy of a stopped host's file is; the other mode has its own test.
                    Connection::open(&file)?
                        .query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
                    backups.push((file, model.clone()));
                }
            }
            let now: Vec<_> = model.clone().into_iter().collect();
            assert_eq!(keys(&ledger)?, now, "{story}");
        }
        let Some((backup, held)) = backups.get(rng.index(backups.len().max(1))?).cloned() else {
            continue;
        };
        let held: Vec<_> = held.into_iter().collect();
        // Every lease of the running host has read the store, as a host's have.
        keys(&Ledger::open_shelved(&shelves, &state)?)?;
        let store = state.join("executor.db");
        if rng.index(3)? == 0 {
            std::fs::copy(&backup, root.join("next.db"))?;
            std::fs::rename(root.join("next.db"), &store)?;
        } else {
            std::fs::copy(&backup, &store)?;
        }
        if rng.index(4)? == 0 {
            super::remove_beside(&store)?;
        }
        let restarted = root.join("restarted");
        image(&state, &restarted)?;
        let mut sees =
            |host, opened| tally.sees(&format!("seed {seed}: the {host} host"), &held, opened);
        if rng.index(2)? == 0 {
            sees("running", Ledger::open_shelved(&shelves, &state))?;
            sees("running again", Ledger::open_shelved(&shelves, &state))?;
            sees("reloading", Ledger::open(&state))?;
        }
        sees("restarted", Ledger::open(&restarted))?;
        sees("restarted again", Ledger::open(&restarted))?;
        // A clean stop closes each idle connection, the last with the old log still open.
        drop(shelves);
        sees("stopped and started", Ledger::open(&state))?;
        sees("started again", Ledger::open(&state))?;
    }
    assert!(
        tally.typed > 40 && tally.read > 40,
        "the seeds reached both ends: {tally:?}"
    );
    Ok(())
}

/// A backup in rollback mode, as `VACUUM INTO` and an earlier restore leave one, is refused over
/// a live store at once: the open does not wait for the connections that hold the store.
#[test]
fn sim_restore_a_backup_in_rollback_mode_over_a_live_store_is_refused_without_a_wait() -> TestResult
{
    let root = scratch("restore-rollback")?;
    let state = root.join("state");
    let backup = root.join("backup.db");
    let host = Ledger::open(&state)?;
    issue(&host, "acme", 1)?;
    host.conn
        .execute("VACUUM INTO ?1", [backup.display().to_string()])?;
    issue(&host, "mallory", 2)?;
    std::fs::copy(&backup, state.join("executor.db"))?;
    let asked = std::time::Instant::now();
    assert!(overwritten(&Ledger::open(&state)));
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

/// A host killed at every point of a checkpoint that carries a new key and new pages: the pages
/// before the point are written and the file is as short as that leaves it. The next open
/// replays the log and serves; it is never taken for a copy.
#[test]
fn sim_restore_a_kill_at_any_page_of_a_checkpoint_is_never_taken_for_a_copy() -> TestResult {
    let root = scratch("restore-torn")?;
    let state = root.join("state");
    let ledger = Ledger::open(&state)?;
    issue(&ledger, "acme", 1)?;
    ledger
        .conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    let store = state.join("executor.db");
    let before = std::fs::read(&store)?;
    // The key change as it stands between its commit and its checkpoint.
    fill(&ledger, 1, 12 * PAGE)?;
    ledger.conn.execute_batch(&format!(
        "BEGIN; INSERT INTO tenant_keys VALUES ('beta', '{}'); PRAGMA application_id = 77; \
         INSERT INTO key_epochs(token) VALUES (77); COMMIT;",
        digest(2)
    ))?;
    let log = std::fs::read(state.join("executor.db-wal"))?;
    ledger.settle_keys()?;
    let after = std::fs::read(&store)?;
    let pages = after
        .len()
        .checked_div(PAGE)
        .ok_or(SimError::Missing("a page"))?;
    assert!(
        after.len() > before.len() && before != after,
        "the checkpoint grew the file"
    );
    for written in 0..=pages {
        let cut = written.saturating_mul(PAGE);
        let mut torn = before.clone();
        let whole = after
            .get(..cut)
            .ok_or(SimError::Missing("the pages written"))?;
        torn.splice(..cut.min(before.len()), whole.iter().copied());
        let killed = root.join(format!("killed-{written}"));
        std::fs::create_dir_all(&killed)?;
        std::fs::write(killed.join("executor.db"), &torn)?;
        std::fs::write(killed.join("executor.db-wal"), &log)?;
        let next = Ledger::open(&killed).map_err(|cause| format!("page {written}: {cause}"))?;
        assert_eq!(tenants(&next)?, ["acme", "beta"], "page {written}");
        next.settle_keys()?;
        assert_eq!(known(&next.conn)?, 1, "page {written}: settled");
    }
    Ok(())
}

/// Many processes' worth of connections change keys, write and open at once: none is refused,
/// every key lands, and one token is left once they are done.
#[test]
fn sim_restore_keys_changed_from_many_connections_at_once_refuse_nobody() -> TestResult {
    const THREADS: usize = 8;
    const TURNS: usize = 12;
    // One key from the start, and one a turn from every second thread.
    const ISSUED: usize = 1 + 4 * TURNS;
    let state = scratch("restore-threads")?;
    issue(&Ledger::open(&state)?, "acme", 1)?;
    let shelves = Shelves::default();
    let gate = std::sync::Barrier::new(THREADS);
    std::thread::scope(|scope| -> Result<(), String> {
        let workers: Vec<_> = (0..THREADS)
            .map(|thread| {
                let (gate, state, shelves) = (&gate, &state, &shelves);
                scope.spawn(move || -> Result<(), String> {
                    gate.wait();
                    for turn in 0..TURNS {
                        let told = |cause: &dyn std::fmt::Display| {
                            format!("thread {thread} turn {turn}: {cause}")
                        };
                        let ledger = if turn.is_multiple_of(3) {
                            Ledger::open(state)
                        } else {
                            Ledger::open_shelved(shelves, state)
                        }
                        .map_err(|cause| told(&cause))?;
                        if thread.is_multiple_of(2) {
                            issue(&ledger, &format!("t{thread}-{turn}"), turn)
                                .map_err(|cause| told(&cause))?;
                        } else {
                            fill(&ledger, turn, 40 * PAGE).map_err(|cause| told(&cause))?;
                        }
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
    let ledger = Ledger::open(&state)?;
    assert_eq!(tenants(&ledger)?.len(), ISSUED);
    ledger.settle_keys()?;
    assert_eq!(known(&ledger.conn)?, 1);
    Ok(())
}

/// A store from before the key epochs, its keys in it: it opens, its keys get their first
/// token once they are read for a host, and a copy of the old file over it is then refused.
#[test]
fn sim_restore_a_store_from_before_the_epochs_is_guarded_once_a_host_read_it() -> TestResult {
    let root = scratch("restore-upgrade")?;
    let state = root.join("state");
    issue(&Ledger::open(&state)?, "acme", 1)?;
    before_the_epochs(&state.join("executor.db"))?;
    let backup = root.join("old.db");
    std::fs::copy(state.join("executor.db"), &backup)?;
    let host = Ledger::open(&state)?;
    let first = host.key_epoch()?;
    host.settle_keys()?;
    assert_ne!(
        host.key_epoch()?,
        first,
        "the keys got a token of their own"
    );
    issue(&host, "mallory", 2)?;
    std::fs::copy(&backup, state.join("executor.db"))?;
    assert!(
        overwritten(&Ledger::open(&state)),
        "the old file was served under the new log"
    );
    drop(host);
    Ok(())
}

/// Leases taken before a backup lands on the store and written through after it, past the log at
/// which SQLite would checkpoint: not their commits, their key changes, a settled epoch nor
/// their close write one byte into the copy, so the host's next look and the next open refuse it.
#[test]
fn sim_restore_a_lease_held_across_the_copy_never_writes_its_log_into_it() -> TestResult {
    for seed in 0..12_u64 {
        let mut rng = Seeded::from_seed(0x1052_4E1D | (seed << 32));
        let root = scratch("restore-held-lease")?;
        let state = root.join("state");
        let store = state.join("executor.db");
        issue(&Ledger::open(&state)?, "acme", 1)?;
        let copied = std::fs::read(&store)?;
        let shelves = Shelves::default();
        let held = if seed.is_multiple_of(2) {
            Ledger::open_shelved(&shelves, &state)?
        } else {
            Ledger::open(&state)?
        };
        fill(&held, 0, rng.index(8 * PAGE)?)?;
        issue(&Ledger::open(&state)?, "mallory", 2)?;
        fill(&held, 0, rng.index(8 * PAGE)?)?;
        std::fs::write(&store, &copied)?;
        for number in 0..30 {
            fill(&held, number, 40 * PAGE)?;
        }
        assert!(
            std::fs::metadata(state.join("executor.db-wal"))?.len() > 1_000 * u64::try_from(PAGE)?,
            "seed {seed}: the log is past SQLite's own limit"
        );
        match rng.index(3)? {
            0 => assert!(matches!(
                held.set_tenant_key("beta", &digest(3), LIMIT),
                Err(ExecError::StoreOverwritten { .. })
            )),
            1 => assert!(held.conn.checkpoint("TRUNCATE").is_err()),
            _ => {}
        }
        assert!(
            matches!(probe(&store), Err(ExecError::StoreOverwritten { .. })),
            "seed {seed}: the host's look took the copy for its store"
        );
        drop(held);
        drop(shelves);
        assert!(
            std::fs::read(&store)? == copied,
            "seed {seed}: the old log was written into the copy"
        );
        assert!(overwritten(&Ledger::open(&state)), "seed {seed}");
    }
    Ok(())
}

/// No commit checkpoints, so leases do: a store written to for long keeps a bounded log with its
/// pages in the file, and the last connection to close leaves the file alone.
#[test]
fn sim_restore_leases_keep_the_log_short_and_the_last_close_folds_it() -> TestResult {
    let mut rng = Seeded::from_seed(0x1052_7213);
    let state = scratch("restore-log-bound")?;
    let log = state.join("executor.db-wal");
    let shelves = Shelves::default();
    let mut written = 0_usize;
    for number in 0..160 {
        let bytes = (32 * PAGE).saturating_add(rng.index(32 * PAGE)?);
        fill(&Ledger::open_shelved(&shelves, &state)?, number, bytes)?;
        written = written.saturating_add(bytes);
        let long = std::fs::metadata(&log)?.len();
        assert!(long < 6 << 20, "turn {number}: the log is {long} bytes");
    }
    assert!(written > 24 << 20, "the seeds wrote {written} bytes");
    drop(shelves);
    assert!(!log.exists(), "the last close left the log");
    assert!(std::fs::metadata(state.join("executor.db"))?.len() > u64::try_from(written)?);
    Ok(())
}

/// Another program sits in a read, or in a write, for as long as it likes. A key change under
/// the reader is stored at once and settling returns under either, the store's own patience as
/// it was; once the program is gone, settling finishes and the guard is whole again.
#[test]
fn sim_restore_keys_change_while_another_program_holds_the_store() -> TestResult {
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
        let asked = std::time::Instant::now();
        if reads {
            assert!(ledger.remove_tenant_key("mallory")?);
        }
        ledger.settle_keys()?;
        assert!(
            asked.elapsed() < std::time::Duration::from_secs(20),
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

/// Two stores from before the epochs, of different keys, get different first tokens, whether a
/// host read them or the same key left both: a host on one sees the other put in its place.
#[test]
fn sim_restore_two_stores_from_before_the_epochs_are_told_apart() -> TestResult {
    let mut rng = Seeded::from_seed(0x1052_01D5);
    for round in 0..8_usize {
        let root = scratch("restore-adopted")?;
        let more = rng.index(4)?;
        let make = |name: &str, last: usize| -> Result<std::path::PathBuf, SimError> {
            let state = root.join(name);
            let ledger = Ledger::open(&state)?;
            issue(&ledger, "bob", 1)?;
            for number in 0..more {
                issue(&ledger, &format!("t{number}"), number)?;
            }
            issue(&ledger, "acme", last)?;
            drop(ledger);
            Connection::open(state.join("executor.db"))?.execute_batch(
                "DELETE FROM key_epochs; INSERT INTO key_epochs VALUES (1, 0); \
                 PRAGMA application_id = 0",
            )?;
            let ledger = Ledger::open(&state)?;
            if round.is_multiple_of(2) {
                ledger.settle_keys()?;
            } else {
                assert!(ledger.remove_tenant_key("bob")?);
            }
            Ok(state)
        };
        let (live, other) = (make("live", 7)?, make("other", 8)?);
        let host = Ledger::open(&live)?;
        let loaded = host.key_epoch()?;
        std::fs::copy(other.join("executor.db"), live.join("executor.db"))?;
        let seen = match probe(&live.join("executor.db")) {
            Ok(now) => loaded.left_by(now),
            Err(ref refused) => matches!(refused, ExecError::StoreOverwritten { .. }),
        };
        assert!(
            seen,
            "round {round}: the other store was taken for this one"
        );
    }
    Ok(())
}

/// Each thing that is no store of ours is refused, the store and its keys stay as they were, and
/// nothing is left beside it.
#[test]
fn sim_restore_refuses_what_is_no_larry_store_and_changes_nothing() -> TestResult {
    let root = scratch("restore-junk")?;
    let state = root.join("state");
    issue(&Ledger::open(&state)?, "acme", 1)?;
    for number in 0..40 {
        fill(&Ledger::open(&state)?, number, PAGE)?;
    }
    let sound = std::fs::read(state.join("executor.db"))?;
    let given = |name: &str| root.join(name);
    std::fs::write(given("empty"), b"")?;
    std::fs::write(given("page.html"), "<html>404 not found</html>".repeat(400))?;
    std::fs::write(
        given("cut"),
        sound
            .get(..sound.len().div_ceil(2))
            .ok_or(SimError::Missing("half"))?,
    )?;
    Connection::open(given("other"))?
        .execute_batch("CREATE TABLE notes(x); PRAGMA user_version = 5")?;
    std::fs::write(given("newer"), &sound)?;
    Connection::open(given("newer"))?.execute_batch(&format!(
        "PRAGMA user_version = {}",
        EPOCH_VERSION.saturating_add(1)
    ))?;
    let mut rng = Seeded::from_seed(0x1052_BAD0);
    for round in 0..8 {
        // Page 1 is spared, so the file still opens and only the whole check finds the damage.
        let mut broken = sound.clone();
        for _ in 0..PAGE {
            let at = PAGE.saturating_add(rng.index(sound.len().saturating_sub(PAGE))?);
            if let Some(byte) = broken.get_mut(at) {
                *byte = !*byte;
            }
        }
        std::fs::write(given(&format!("broken-{round}")), broken)?;
    }
    let mut listed: Vec<String> = ["empty", "page.html", "cut", "other", "newer", "absent", "."]
        .map(String::from)
        .to_vec();
    listed.extend((0..8).map(|round| format!("broken-{round}")));
    let names = |dir: &Path| -> Result<BTreeSet<std::ffi::OsString>, SimError> {
        std::fs::read_dir(dir)?
            .map(|entry| Ok(entry?.file_name()))
            .collect()
    };
    let there = names(&state)?;
    for name in listed {
        let refused = restore(&state, &given(&name));
        assert!(
            matches!(
                refused,
                Err(ExecError::Restore(
                    RestoreError::NotAStore { .. } | RestoreError::Backup { .. }
                ))
            ),
            "{name}: {refused:?}"
        );
        assert_eq!(names(&state)?, there, "{name}: something was left behind");
        assert_eq!(std::fs::read(state.join("executor.db"))?, sound, "{name}");
    }
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme"]);
    Ok(())
}

/// A backup taken with its log beside it brings the log's keys too, one beside another file's
/// log is refused, the replaced store is kept whole, what a killed restore left is cleared, and
/// an empty state directory takes a restore as well.
#[test]
fn sim_restore_takes_a_backup_with_its_log_and_keeps_the_store_it_replaced() -> TestResult {
    let root = scratch("restore-log")?;
    let (state, copied, other) = (root.join("state"), root.join("copied"), root.join("other"));
    let ledger = Ledger::open(&state)?;
    issue(&ledger, "acme", 1)?;
    std::fs::create_dir_all(&other)?;
    std::fs::copy(state.join("executor.db"), other.join("executor.db"))?;
    issue(&ledger, "beta", 2)?;
    fill(&ledger, 1, PAGE)?;
    image(&state, &copied)?;
    std::fs::copy(state.join("executor.db-wal"), other.join("executor.db-wal"))?;
    issue(&ledger, "mallory", 3)?;
    drop(ledger);
    let refused = restore(&state, &other.join("executor.db")).map_err(|cause| cause.to_string());
    assert!(
        refused
            .as_ref()
            .is_err_and(|text| text.contains("another file's")),
        "{refused:?}"
    );
    for left in [
        "executor.db.restore",
        "executor.db.restore-wal",
        "executor.db.replaced",
    ] {
        std::fs::write(state.join(left), b"left by a killed restore")?;
    }
    let restored = restore(&state, &copied.join("executor.db"))?;
    assert_eq!(restored, state.join("executor.db"));
    assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme", "beta"]);
    assert!(
        !state.join("executor.db.restore-wal").exists(),
        "the copy's log stayed"
    );
    let kept = root.join("kept");
    std::fs::create_dir_all(&kept)?;
    std::fs::copy(state.join("executor.db.replaced"), kept.join("executor.db"))?;
    assert_eq!(tenants(&Ledger::open(&kept)?)?, ["acme", "beta", "mallory"]);
    let fresh = root.join("fresh");
    restore(&fresh, &copied.join("executor.db"))?;
    assert_eq!(tenants(&Ledger::open(&fresh)?)?, ["acme", "beta"]);
    Ok(())
}

/// A store is another copy when its epoch is older, or is the same row with another token; a
/// later one and the same one are its own life.
#[test]
fn an_older_or_a_forked_epoch_is_another_copy() {
    let at = |id, token| Epoch { id, token };
    assert!(at(3, 9).left_by(at(2, 9)));
    assert!(at(3, 9).left_by(at(3, 8)));
    assert!(!at(3, 9).left_by(at(3, 9)));
    assert!(!at(3, 9).left_by(at(4, 1)));
}

/// Keys settled long ago and a log that holds report rows alone, begun by a new open, by a trim,
/// by the scrub's checkpoint or by another program's: a backup with other keys copied over the
/// file, and over a killed host's, is refused, and no page of it is mixed with the log's.
#[test]
fn sim_restore_a_log_with_no_key_change_still_refuses_a_copy() -> TestResult {
    for seed in 0..16_u64 {
        let mut rng = Seeded::from_seed(0x1052_0106 | (seed << 32));
        let root = scratch("restore-plain-log")?;
        let state = root.join("state");
        let store = state.join("executor.db");
        let backup = root.join("backup.db");
        issue(&Ledger::open(&state)?, "acme", 1)?;
        fill(&Ledger::open(&state)?, 0, rng.index(30 * PAGE)?)?;
        std::fs::copy(&store, &backup)?;
        if seed.is_multiple_of(3) {
            before_the_epochs(&backup)?;
        }
        issue(&Ledger::open(&state)?, "mallory", 2)?;
        fill(&Ledger::open(&state)?, 1, rng.index(60 * PAGE)?)?;
        let shelves = Shelves::default();
        let lease = || Ledger::open_shelved(&shelves, &state);
        lease()?.settle_keys()?;
        fill(&lease()?, 2, 10)?;
        match seed % 4 {
            0 => {}
            1 => {
                fill(&lease()?, 3, 5 << 20)?;
                drop(lease()?);
            }
            2 => assert!(!lease()?.conn.checkpoint("TRUNCATE")?),
            _ => {
                Connection::open(&store)?.query_row(
                    "PRAGMA wal_checkpoint(TRUNCATE)",
                    [],
                    |_| Ok(()),
                )?;
                fill(&lease()?, 3, 10)?;
                drop(lease()?);
            }
        }
        // Within the pages the file has, so nothing but larry's own mark brings the epochs to the log.
        lease()?.conn.execute("UPDATE filler SET n = n + 1", [])?;
        std::fs::copy(&backup, &store)?;
        let killed = root.join("killed");
        image(&state, &killed)?;
        assert!(overwritten(&lease()), "seed {seed}: the running host");
        assert!(overwritten(&Ledger::open(&state)), "seed {seed}: a reload");
        drop(shelves);
        assert!(overwritten(&Ledger::open(&state)), "seed {seed}: a stop");
        assert!(overwritten(&Ledger::open(&killed)), "seed {seed}: a kill");
        restore(&state, &backup)?;
        assert_eq!(tenants(&Ledger::open(&state)?)?, ["acme"], "seed {seed}");
    }
    Ok(())
}

/// The names, links and owners a restore meets.
#[path = "sim_restore_files.rs"]
mod files;
