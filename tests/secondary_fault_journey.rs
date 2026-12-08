//! larry#515: a failed run's secondary cleanup faults are told, one typed event each, beside
//! the failure the run already returns.
//!
//! Requirement proved (ADR 0169): a fault in releasing the run lock or removing the run's
//! journal never replaces the task's own failure and is never dropped. Source: OWASP ASVS
//! 4.0.3 section 7.4 (error handling), which asks that a failure is handled and logged rather
//! than lost; POSIX `unlink(2)`, which refuses a directory, is the injected fault.

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
#[path = "support/origin.rs"]
mod origin;

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsStr;

use larry_cli::{spawn_larry_args, stderr_of};
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;
use origin::fixture;

/// Seeds swept: each runs the shipped binary once.
const SEEDS: u64 = 8;

/// The mask bit that turns the run lock into a directory.
const LOCK: u64 = 1;
/// The mask bit that turns the journal into a directory.
const JOURNAL: u64 = 2;

/// The acceptance command: it swaps the files `mask` names for directories, which `unlink`
/// refuses, then removes the clone's git directory so the run itself fails after it.
fn sabotage(mask: u64) -> String {
    let mut script = String::from("run=$(basename \"$(dirname \"$PWD\")\"); j=../../../journals; ");
    for (bit, extension) in [(LOCK, "lock"), (JOURNAL, "journal")] {
        if mask & bit != 0 {
            let one = format!("rm \"$j/$run.{extension}\" && mkdir \"$j/$run.{extension}\" && ");
            script.push_str(&one);
        }
    }
    script.push_str("rm -rf ../git");
    script
}

/// The names of the `run` events on `stderr`, each with the state directory it carried.
fn run_events(stderr: &str) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let mut found = Vec::new();
    for line in stderr.lines().filter(|line| line.starts_with('{')) {
        let event: Value = json::from_slice(line.as_bytes())?;
        if let Some(name) = event.get("run").and_then(Value::as_str) {
            let state = event
                .get("state")
                .and_then(Value::as_str)
                .ok_or("a run event names its state directory")?;
            found.push((name.to_owned(), state.to_owned()));
        }
    }
    Ok(found)
}

#[test]
fn sim_a_failed_run_reports_each_secondary_cleanup_fault() -> Result<(), Box<dyn Error>> {
    let mut drawn = BTreeSet::new();
    for seed in 0..SEEDS {
        let mask = Seeded::from_seed(seed).below(3)?.saturating_add(1);
        drawn.insert(mask);
        let (state, repo) = fixture()?;
        let task = json!({
            "repo": repo.path().display().to_string(),
            "base": "HEAD",
            "acceptance": [["sh", "-c", sabotage(mask)]],
        })
        .to_string();
        // The sabotage writes into the state directory, which a confined command never does,
        // so the operator's opt-out runs it (larry#498).
        let env: [(&str, &OsStr); 2] = [
            ("LARRY_STATE_DIR", state.path().as_os_str()),
            ("LARRY_EXEC_OPEN", OsStr::new("1")),
        ];
        let output = spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?;
        let stderr = stderr_of(&output);

        assert_eq!(
            output.status.code(),
            Some(1),
            "seed {seed}: the run's own failure stays the outcome: {stderr}"
        );
        assert!(
            stderr
                .lines()
                .any(|line| !line.starts_with('{') && line.contains("git")),
            "seed {seed}: the primary failure is named: {stderr}"
        );
        let canonical = std::fs::canonicalize(state.path())?.display().to_string();
        let mut expected = Vec::new();
        if mask & LOCK != 0 {
            expected.push((String::from("lock_kept"), canonical.clone()));
        }
        if mask & JOURNAL != 0 {
            expected.push((String::from("journal_kept"), canonical));
        }
        let mut found = run_events(&stderr)?;
        found.sort();
        expected.sort();
        assert_eq!(
            found, expected,
            "seed {seed}: one typed event per secondary fault: {stderr}"
        );
    }
    assert_eq!(
        drawn,
        BTreeSet::from([LOCK, JOURNAL, LOCK | JOURNAL]),
        "the seeds reach the lock, the journal and both"
    );
    Ok(())
}
