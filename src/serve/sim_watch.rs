//! The running host's watch met by what an operator does beside it (larry#1052): its own key
//! commands are left to SIGHUP (ADR 0040), and an older copy put in the store's place is seen
//! at the next look, whether or not a log hides it. Source: CWE-672, CWE-613 (a credential
//! that outlives its removal).

use std::error::Error;
use std::sync::RwLock;

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::seeded::Seeded;

use super::super::{Keys, authenticate, forget, issue_key, reload, revoke_key, store_env};
use super::{Seen, StoreWatch};
use crate::executor::sim_tree::scratch;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Seeded key commands beside a host are never taken for a copy; then an earlier copy, over the
/// file or renamed onto it, is seen by the next look, once, and the reload admits only its keys.
#[test]
fn sim_the_watch_leaves_key_commands_alone_and_sees_every_older_copy() -> TestResult {
    for seed in 0..24_u64 {
        let mut rng = Seeded::from_seed(0x1052_5EE0 | seed);
        let root = scratch("serve-watch")?;
        let state = root.join("state").display().to_string();
        let store = root.join("state/executor.db");
        let env = store_env(&state);
        let acme = issue_key(&env, "acme")?;
        let backup = root.join("backup.db");
        std::fs::copy(&store, &backup)?;
        let mallory = issue_key(&env, "mallory")?;
        for number in 0..rng.index(4)? {
            issue_key(&env, &format!("t{number}"))?;
        }
        let snapshot = RwLock::new(Keys::load(&env)?);
        let mut watch = StoreWatch::new(&state);
        for step in 0..8 {
            match rng.index(3)? {
                0 => drop(issue_key(&env, "beta")?),
                1 => match revoke_key(&env, "beta") {
                    Ok(()) | Err(super::super::ServeError::NoKey { .. }) => {}
                    Err(cause) => return Err(cause.into()),
                },
                _ => {}
            }
            assert!(
                watch.look(&snapshot) != Seen::Replaced,
                "seed {seed} step {step}: a key command"
            );
        }
        let admits = |tenant: &str, key: &str| {
            matches!(
                authenticate(&snapshot, tenant, Some(key)),
                super::super::Auth::Admitted(_)
            )
        };
        assert!(
            admits("mallory", &mallory),
            "seed {seed}: the host has read no copy"
        );
        if rng.index(2)? == 0 {
            std::fs::copy(&backup, &store)?;
        } else {
            std::fs::rename(&backup, &store)?;
        }
        assert!(
            watch.look(&snapshot) == Seen::Replaced,
            "seed {seed}: the copy was not seen"
        );
        forget(&snapshot);
        assert!(
            !admits("acme", &acme),
            "seed {seed}: a forgotten key was admitted"
        );
        assert_eq!(reload(&snapshot, &state)?, 1, "seed {seed}");
        assert!(
            admits("acme", &acme) && !admits("mallory", &mallory),
            "seed {seed}"
        );
        assert!(
            watch.look(&snapshot) != Seen::Replaced,
            "seed {seed}: the copy was seen twice"
        );
    }
    Ok(())
}

/// A store that is not there yet says nothing; one that cannot be read is asked about once more
/// before the host stops trusting its keys, and a change that reads well clears the first miss.
#[test]
fn sim_the_watch_asks_twice_before_a_store_it_cannot_read_ends_the_keys() -> TestResult {
    let root = scratch("serve-watch-junk")?;
    let state = root.join("state").display().to_string();
    let store = root.join("state/executor.db");
    let env = store_env(&state);
    issue_key(&env, "acme")?;
    let sound = std::fs::read(&store)?;
    let snapshot = RwLock::new(Keys::load(&env)?);
    let mut watch = StoreWatch::new(&state);
    std::fs::rename(&store, root.join("aside.db"))?;
    assert!(
        watch.look(&snapshot) != Seen::Replaced,
        "a store moved aside says nothing"
    );
    for _ in 0..2 {
        std::fs::write(&store, "<html>404 not found</html>".repeat(400))?;
        assert!(
            watch.look(&snapshot) != Seen::Replaced,
            "one miss is not two"
        );
        std::fs::write(&store, &sound)?;
        assert!(
            watch.look(&snapshot) != Seen::Replaced,
            "the same store is no copy"
        );
    }
    std::fs::write(&store, "<html>404 not found</html>".repeat(400))?;
    assert!(watch.look(&snapshot) != Seen::Replaced);
    assert!(
        watch.look(&snapshot) == Seen::Replaced,
        "a second miss ends the keys"
    );
    Ok(())
}

/// A reload while another program sits in a read, a revocation just stored: the host reads the
/// keys that are left, and is not left with none because the store is busy.
#[test]
fn sim_a_reload_beside_a_pinned_reader_admits_the_keys_that_are_left() -> TestResult {
    let root = scratch("serve-watch-pinned")?;
    let state = root.join("state").display().to_string();
    let env = store_env(&state);
    issue_key(&env, "acme")?;
    issue_key(&env, "mallory")?;
    let snapshot = RwLock::new(Keys::load(&env)?);
    let reader = Connection::open(root.join("state/executor.db"))?;
    reader.execute_batch("BEGIN; SELECT * FROM tenant_keys")?;
    revoke_key(&env, "mallory")?;
    assert_eq!(reload(&snapshot, &state)?, 1);
    drop(reader);
    Ok(())
}

/// A backup put back through SQLite itself, `sqlite3 executor.db ".restore backup.db"`, while the
/// host has the store open lands in the log and leaves the file as it was: the next look sees it.
#[test]
fn sim_the_watch_sees_a_backup_that_landed_in_the_log_alone() -> TestResult {
    let root = scratch("serve-watch-log")?;
    let state = root.join("state").display().to_string();
    let store = root.join("state/executor.db");
    let backup = root.join("backup.db");
    let env = store_env(&state);
    issue_key(&env, "acme")?;
    std::fs::copy(&store, &backup)?;
    issue_key(&env, "mallory")?;
    let snapshot = RwLock::new(Keys::load(&env)?);
    let host = Connection::open(&store)?;
    host.query_row("SELECT count(*) FROM tenant_keys", [], |_| Ok(()))?;
    let mut watch = StoreWatch::new(&state);
    assert!(watch.look(&snapshot) != Seen::Replaced);
    assert!(watch.look(&snapshot) != Seen::Replaced);
    let before = std::fs::read(&store)?;
    let other = Connection::open(&store)?;
    other.execute("ATTACH ?1 AS old", [backup.display().to_string()])?;
    let token: i64 = other.query_row("PRAGMA old.application_id", [], |row| row.get(0))?;
    // `.restore` writes the backup's pages in one transaction; these are the ones that hold keys.
    other.execute_batch(&format!(
        "BEGIN; DELETE FROM main.tenant_keys; \
         INSERT INTO main.tenant_keys SELECT * FROM old.tenant_keys; \
         DELETE FROM main.key_epochs; INSERT INTO main.key_epochs SELECT * FROM old.key_epochs; \
         PRAGMA main.application_id = {token}; COMMIT"
    ))?;
    assert!(
        std::fs::read(&store)? == before,
        "the backup is in the log alone"
    );
    assert!(
        watch.look(&snapshot) == Seen::Replaced,
        "the backup was not seen"
    );
    drop(host);
    Ok(())
}
