//! A running host whose system has no SIGHUP, met by the key commands an operator runs beside it
//! (larry#1091, ADR 0275), and one that has it. Source: CWE-613 (a credential that outlives its
//! removal), CWE-672, OWASP's Logging Cheat Sheet (an event is one record). The reference is the
//! keys the commands left, counted here and never read from the host.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, RwLock};

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;

use super::super::watch::StoreWatch;
use super::super::{Auth, Keys, authenticate, issue_key, observe, revoke_key, store_env};
use super::Reader;
use crate::executor::sim_tree::scratch;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The tenants whose keys the commands change.
const NAMES: [&str; 3] = ["ada", "bo", "cy"];

/// A reader over the store in `state`, which `follows` key commands or waits for SIGHUP.
fn reader(state: &str, follows: bool) -> Result<(Reader, observe::Writer), Box<dyn Error>> {
    let (observed, writer) = observe::start()?;
    let snapshot = Arc::new(RwLock::new(Keys::load(&store_env(state))?));
    let reader = Reader {
        state: Box::from(state),
        snapshot,
        observed,
        follows,
        outage: None,
    };
    Ok((reader, writer))
}

/// Whether `reader`'s host admits `key` as `tenant`.
fn admits(reader: &Reader, tenant: &str, key: &str) -> bool {
    matches!(
        authenticate(&reader.snapshot, tenant, Some(key)),
        Auth::Admitted(_)
    )
}

/// `reader`'s `reload_total`: one count is one reload line.
fn reloads(reader: &Reader) -> Result<Value, Box<dyn Error>> {
    let metrics: Value = json::from_slice(&reader.observed.metrics("ada"))?;
    Ok(metrics.get("reload_total").ok_or("reload_total")?.clone())
}

/// Seeded commands between two looks, none to a dozen: the next look admits exactly the keys that
/// are left, with one line for all of them and none when nothing changed.
#[test]
fn sim_a_host_without_a_signal_takes_up_every_key_command_at_its_next_look() -> TestResult {
    for seed in 0..12_u64 {
        let mut rng = Seeded::from_seed(0x1091_0000 | seed);
        let root = scratch("serve-follow")?;
        let state = root.join("state").display().to_string();
        let env = store_env(&state);
        let mut held = BTreeMap::from([("ada", issue_key(&env, "ada")?)]);
        let mut dead: Vec<(&str, String)> = Vec::new();
        let (mut reader, writer) = reader(&state, true)?;
        let mut watch = StoreWatch::new(&state);
        let mut lines = 0_u64;
        for look in 0..8 {
            let commands = rng.index(13)?;
            let mut changed = false;
            for _ in 0..commands {
                let name = *NAMES.get(rng.index(NAMES.len())?).ok_or("a name")?;
                if rng.index(3)? > 0 {
                    dead.extend(
                        held.insert(name, issue_key(&env, name)?)
                            .map(|old| (name, old)),
                    );
                    changed = true;
                } else if let Some(old) = held.remove(name) {
                    revoke_key(&env, name)?;
                    dead.push((name, old));
                    changed = true;
                }
            }
            reader.look(&mut watch, false);
            lines = lines.saturating_add(u64::from(changed));
            for (name, key) in &held {
                assert!(
                    admits(&reader, name, key),
                    "seed {seed} look {look}: {name}"
                );
            }
            for &(name, ref key) in &dead {
                assert!(
                    !admits(&reader, name, key),
                    "seed {seed} look {look}: a dead key of {name} was admitted"
                );
            }
            assert_eq!(
                reloads(&reader)?,
                json!({ "ok": lines, "failed": 0 }),
                "seed {seed} look {look}: {commands} commands"
            );
        }
        writer.finish(&reader.observed)?;
    }
    Ok(())
}

/// A revoke that lands after a read took the state of the keys and before the host has them: the
/// read may still admit the key, and the look after it does not.
#[test]
fn sim_a_revoke_that_lands_while_a_read_runs_is_seen_by_the_next_look() -> TestResult {
    let root = scratch("serve-follow-race")?;
    let state = root.join("state").display().to_string();
    let env = store_env(&state);
    let ada = issue_key(&env, "ada")?;
    // The reader's own load is the read that runs.
    let (mut reader, writer) = reader(&state, true)?;
    revoke_key(&env, "ada")?;
    assert!(
        admits(&reader, "ada", &ada),
        "the read began before the revoke"
    );
    let mut watch = StoreWatch::new(&state);
    reader.look(&mut watch, false);
    assert!(!admits(&reader, "ada", &ada), "the revoke was missed");
    writer.finish(&reader.observed)?;
    Ok(())
}

/// A rotation whose new row is damaged: the read it causes fails, so the host admits no one and says
/// so once, by the rules every failed read has; no look after it says it again.
#[test]
fn sim_a_key_command_whose_read_fails_admits_no_one_and_is_said_once() -> TestResult {
    let root = scratch("serve-follow-damaged")?;
    let state = root.join("state").display().to_string();
    let env = store_env(&state);
    issue_key(&env, "ada")?;
    let bo = issue_key(&env, "bo")?;
    let (mut reader, writer) = reader(&state, true)?;
    let mut watch = StoreWatch::new(&state);
    issue_key(&env, "ada")?;
    let program = Connection::open(root.join("state/executor.db"))?;
    program.execute(
        "UPDATE tenant_keys SET digest = ?1 WHERE tenant = 'ada'",
        ["z".repeat(64)],
    )?;
    drop(program);
    for look in 0..3 {
        reader.look(&mut watch, false);
        assert!(!admits(&reader, "bo", &bo), "look {look}: a key was kept");
        assert_eq!(
            reloads(&reader)?,
            json!({ "ok": 0, "failed": 1 }),
            "look {look}"
        );
    }
    writer.finish(&reader.observed)?;
    Ok(())
}

/// Where SIGHUP is the rule a look reads no key command, and the signal does (ADR 0040).
#[test]
fn sim_a_host_with_a_signal_leaves_key_commands_to_it() -> TestResult {
    let root = scratch("serve-signalled")?;
    let state = root.join("state").display().to_string();
    let env = store_env(&state);
    let ada = issue_key(&env, "ada")?;
    let (mut reader, writer) = reader(&state, false)?;
    let mut watch = StoreWatch::new(&state);
    revoke_key(&env, "ada")?;
    for _ in 0..3 {
        reader.look(&mut watch, false);
        assert!(admits(&reader, "ada", &ada), "read with no signal");
    }
    reader.look(&mut watch, true);
    assert!(!admits(&reader, "ada", &ada), "the signal was not heard");
    assert_eq!(reloads(&reader)?, json!({ "ok": 1, "failed": 0 }));
    writer.finish(&reader.observed)?;
    Ok(())
}
