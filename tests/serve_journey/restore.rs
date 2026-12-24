//! A module of `serve_journey`: an operator puts yesterday's store back, with `larry restore`
//! and with `cp` (larry#1052, ADR 0269).
//!
//! Source: SQLite "How To Corrupt An SQLite Database File" (1.2, 1.3), CWE-672 and CWE-613.
//! Requirement proved, over the shipped binary: `larry restore` is refused beside a running
//! host and changes nothing; after it, a host admits the backup's keys and no other; a copy over
//! a running host's file ends the keys it lacks with no SIGHUP; and a copy under the log of a
//! killed host refuses the start until `larry restore`.

use std::error::Error;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use lgwks_std::json::{self, Value};

use super::serve_cli::{Serving, fresh_state_dir, get, issue_key};
use super::{ACME_PROBE, TestResult, coverage, journal_key, refusal, start_on};

/// The probe of the tenant whose key the backup lacks.
const MALLORY_PROBE: &str = "/t/mallory/healthz";

/// `larry restore` with `words` after it, over `state`.
fn restore_words(state: &Path, words: &[&Path]) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .arg("restore")
        .args(words)
        .env_clear()
        .env("LARRY_STATE_DIR", state)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null());
    journal_key::keyed_command(&mut command, &[("LARRY_STATE_DIR", state.as_os_str())])?;
    coverage::forward(&mut command);
    Ok(command.output()?)
}

/// `larry restore <backup>` over `state`.
fn restore(state: &Path, backup: &Path) -> Result<Output, Box<dyn Error>> {
    restore_words(state, &[backup])
}

/// The status of one keyed probe.
fn probed(host: &Serving, path: &str, key: &str) -> Result<u16, Box<dyn Error>> {
    Ok(get(host.addr(), path, Some(key))?.0)
}

/// Has the host open its store and keep the connection.
fn lease(host: &Serving, key: &str) -> TestResult {
    let (status, body) = get(host.addr(), "/t/acme/receipts", Some(key))?;
    assert_eq!(status, 200, "{body}");
    Ok(())
}

/// The restore is refused while the host runs, on one line and with the store as it was; once
/// the host stopped it lands, and the next host admits the backup's key and not the later one.
#[test]
fn a_restore_waits_for_the_host_to_stop_and_then_revokes_the_later_key() -> TestResult {
    let state = fresh_state_dir()?;
    let store = state.join("executor.db");
    let acme = issue_key(&state, "acme")?;
    let backups = fresh_state_dir()?;
    let backup = backups.join("executor.db");
    std::fs::copy(&store, &backup)?;
    let mallory = issue_key(&state, "mallory")?;
    let mut host = start_on(&state)?;
    let refused = restore(&state, &backup)?;
    let told = String::from_utf8(refused.stderr)?;
    assert_eq!(refused.status.code(), Some(1), "{told}");
    assert!(
        told.lines().count() == 1 && told.contains("stop `larry serve`"),
        "{told}"
    );
    assert_eq!(
        probed(&host, MALLORY_PROBE, &mallory)?,
        200,
        "a refused restore changed nothing"
    );
    assert!(host.signal_and_wait("TERM")?.0.success());
    let done = restore(&state, &backup)?;
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    let printed: Value = json::from_slice(&done.stdout)?;
    assert_eq!(
        printed.get("restored").and_then(Value::as_str),
        store.to_str(),
        "{printed}"
    );
    let kept = printed
        .get("replaced")
        .and_then(Value::as_str)
        .ok_or("the replaced store")?;
    assert!(Path::new(kept).is_file(), "{kept} is the store it replaced");
    let mut next = start_on(&state)?;
    assert_eq!(probed(&next, ACME_PROBE, &acme)?, 200);
    assert_eq!(
        probed(&next, MALLORY_PROBE, &mallory)?,
        401,
        "the later key was admitted"
    );
    assert!(next.signal_and_wait("TERM")?.0.success());
    Ok(())
}

/// A backup copied over the file of a running host, idle or with its store open: the host prints
/// a reload with no signal sent, and from then on the later key gets 401. With its log live the
/// copy is refused, so no key is admitted at all until `larry restore`.
#[test]
fn a_backup_copied_over_a_running_hosts_store_ends_the_later_key_with_no_signal() -> TestResult {
    for open in [false, true] {
        let state = fresh_state_dir()?;
        let store = state.join("executor.db");
        let acme = issue_key(&state, "acme")?;
        let backups = fresh_state_dir()?;
        let backup = backups.join("executor.db");
        std::fs::copy(&store, &backup)?;
        let mut host = start_on(&state)?;
        if open {
            lease(&host, &acme)?;
        }
        // Issued beside the host, so its log holds the key when the host has the store open.
        let mallory = issue_key(&state, "mallory")?;
        host.signal("HUP")?;
        let printed: Value = json::from_str(&host.next_line()?)?;
        assert_eq!(
            printed.get("keyed_tenants").and_then(Value::as_u64),
            Some(2),
            "{printed}"
        );
        assert_eq!(probed(&host, MALLORY_PROBE, &mallory)?, 200);
        std::fs::copy(&backup, &store)?;
        // The totals line of the reload is an event, which `next_line` reads past.
        let printed: Value = json::from_str(&host.next_line()?)?;
        assert_eq!(
            printed.get("reloaded").and_then(Value::as_bool),
            Some(!open),
            "open {open}: {printed}"
        );
        assert_eq!(
            probed(&host, MALLORY_PROBE, &mallory)?,
            401,
            "open {open}: still admitted"
        );
        let kept = if open { 401 } else { 200 };
        assert_eq!(probed(&host, ACME_PROBE, &acme)?, kept, "open {open}");
        assert!(host.signal_and_wait("TERM")?.0.success());
        let done = restore(&state, &backup)?;
        assert!(
            done.status.success(),
            "{}",
            String::from_utf8_lossy(&done.stderr)
        );
        let mut next = start_on(&state)?;
        assert_eq!(probed(&next, ACME_PROBE, &acme)?, 200, "open {open}");
        assert_eq!(probed(&next, MALLORY_PROBE, &mallory)?, 401, "open {open}");
        assert!(next.signal_and_wait("TERM")?.0.success());
    }
    Ok(())
}

/// A host killed with its log live, and the backup copied over the file: no start is served,
/// twice over, until `larry restore` puts the same backup back.
#[test]
fn a_copy_under_a_killed_hosts_log_refuses_the_start_until_it_is_restored() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let backups = fresh_state_dir()?;
    let backup = backups.join("executor.db");
    std::fs::copy(state.join("executor.db"), &backup)?;
    let mut host = start_on(&state)?;
    lease(&host, &acme)?;
    let mallory = issue_key(&state, "mallory")?;
    host.signal_and_wait("KILL")?;
    assert!(
        std::fs::metadata(state.join("executor.db-wal"))?.len() > 0,
        "the log is live"
    );
    std::fs::copy(&backup, state.join("executor.db"))?;
    for _ in 0..2 {
        let told = refusal(start_on(&state), "a store written over")?;
        assert!(told.contains("larry restore <backup>"), "{told}");
    }
    let done = restore(&state, &backup)?;
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    let mut next = start_on(&state)?;
    assert_eq!(probed(&next, ACME_PROBE, &acme)?, 200);
    assert_eq!(probed(&next, MALLORY_PROBE, &mallory)?, 401);
    assert!(next.signal_and_wait("TERM")?.0.success());
    Ok(())
}

/// With no store to replace, the restore makes the state directory's store and says it replaced
/// nothing; a call that names no backup, or two, is refused and makes nothing.
#[test]
fn a_restore_into_an_empty_state_directory_replaces_nothing() -> TestResult {
    let first = fresh_state_dir()?;
    let acme = issue_key(&first, "acme")?;
    let state = fresh_state_dir()?;
    let done = restore(&state, &first.join("executor.db"))?;
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    let printed: Value = json::from_slice(&done.stdout)?;
    assert_eq!(printed.get("replaced"), Some(&Value::Null), "{printed}");
    let mut host = start_on(&state)?;
    assert_eq!(probed(&host, ACME_PROBE, &acme)?, 200);
    assert!(host.signal_and_wait("TERM")?.0.success());
    let empty = fresh_state_dir()?;
    for words in [&[][..], &[Path::new("one"), Path::new("two")]] {
        let refused = restore_words(&empty, words)?;
        assert!(!refused.status.success(), "{words:?}");
    }
    assert_eq!(std::fs::read_dir(&empty)?.count(), 0);
    Ok(())
}
