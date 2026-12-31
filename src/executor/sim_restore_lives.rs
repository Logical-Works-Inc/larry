//! Seeded lives of one store, each ended by a copy over it (larry#1052, ADR 0269). The oracle is a
//! model of the keys beside the store.

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::seeded::Seeded;

use super::super::super::{Ledger, Shelves};
use super::{PAGE, TestResult, digest, fill, image, issue, keys, overwritten};
use crate::executor::ExecError;
use crate::executor::sim_tree::scratch;
use crate::sim_error::SimError;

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

/// One life of a store, as `seed` has it, and what the opens after its copy did.
fn one_life(seed: u64) -> Result<Tally, SimError> {
    let mut tally = Tally::default();
    let mut rng = Seeded::from_seed(0x1052_0000 | seed);
    let root = scratch("restore-lives")?;
    let mut state = root.join("state-0");
    let mut shelves = Shelves::default();
    let mut model = std::collections::BTreeMap::new();
    let mut backups = Vec::new();
    for step in 0..40_usize {
        let story = format!("seed {seed} step {step}");
        let ledger = Ledger::open_shelved(&shelves, &state).map_err(|cause| {
            std::io::Error::other(format!("{story}: larry's own store was refused: {cause}"))
        })?;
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
                Connection::open(&file)?.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
                backups.push((file, model.clone()));
            }
        }
        let now: Vec<_> = model.clone().into_iter().collect();
        assert_eq!(keys(&ledger)?, now, "{story}");
    }
    let Some((backup, held)) = backups.get(rng.index(backups.len().max(1))?).cloned() else {
        return Ok(tally);
    };
    let held: Vec<_> = held.into_iter().collect();
    // Every lease of the running host has read the store, as a host's have.
    keys(&Ledger::open_shelved(&shelves, &state)?)?;
    let store = state.join("executor.db");
    let (renamed, cleared) = (rng.index(3)? == 0, rng.index(4)? == 0);
    // Windows renames nothing over a store that is open and removes no log of one, so there the
    // host is stopped first.
    if cfg!(windows) && (renamed || cleared) {
        shelves = Shelves::default();
    }
    if renamed {
        std::fs::copy(&backup, root.join("next.db"))?;
        std::fs::rename(root.join("next.db"), &store)?;
    } else {
        std::fs::copy(&backup, &store)?;
    }
    if cleared {
        super::super::remove_beside(&store)?;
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
    Ok(tally)
}

/// Seeded lives of one store on a shelf: keys issued, rotated and revoked, pages written,
/// checkpoints of each kind, leases held across them, and the host killed and started again.
/// No open of its own store is ever refused and every one reads the model's keys. Then a
/// backup taken at a seeded moment is copied over the file, or renamed over it with the log
/// left behind: every later open reads that backup's keys or is refused.
#[test]
fn sim_restore_no_life_of_a_store_is_refused_and_no_copy_over_it_serves_a_key_it_lacks()
-> TestResult {
    const LINES: u64 = 16;
    // The seeds side by side: a life waits on its store's flushes, not on a core.
    let lives = std::thread::scope(|scope| {
        let mut started = Vec::new();
        for line in 0..LINES {
            started.push(scope.spawn(move || {
                (0..64_u64)
                    .filter(|seed| seed % LINES == line)
                    .map(one_life)
                    .collect::<Result<Vec<_>, _>>()
            }));
        }
        started
            .into_iter()
            .map(|line| {
                line.join()
                    .map_err(|panic| format!("a seed panicked: {panic:?}"))
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    let (mut lived, mut all) = (0_usize, Tally::default());
    for line in lives {
        for tally in line? {
            lived = lived.saturating_add(1);
            all.refused = all.refused.saturating_add(tally.refused);
            all.typed = all.typed.saturating_add(tally.typed);
            all.read = all.read.saturating_add(tally.read);
        }
    }
    assert_eq!(lived, 64, "every seed lived");
    assert!(
        all.typed > 40 && all.read > 40,
        "the seeds reached both ends: {all:?}"
    );
    Ok(())
}
