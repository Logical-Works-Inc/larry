//! larry#1065: the shipped `larry exec` dies while its task's clone hangs in a smudge filter, by
//! `kill -9` and by a SIGINT to it alone, as a terminal's Ctrl-C now is. The next start ends git
//! and the filter, and never before that is the clone read as a command.
//!
//! Source: git's `gitattributes(5)` (git waits for a smudge filter with no bound) and signal(7)
//! (neither death runs a destructor). A second executor on the same state directory runs a whole
//! task first and leaves the live one's clone alone.

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

use super::held_group::ledger_rows;
use crate::exec_cli::deadline::{PATIENCE, await_until};
use crate::exec_cli::{TempDir, TestResult, fixture, report_of, run_exec, spawn_exec, task_json};

/// Every process whose command line holds `marker`.
fn marked(marker: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let listed = Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=,args="])
        .output()?;
    assert!(listed.status.success(), "ps lists the processes");
    Ok(String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter(|line| line.contains(marker))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect())
}

/// Kills what a failed journey left of the marked processes.
struct Strays(String);

impl Drop for Strays {
    fn drop(&mut self) {
        let left = marked(&self.0).unwrap_or_default();
        if !left.is_empty() {
            drop(Command::new("kill").arg("-9").args(left).status());
        }
    }
}

/// Makes git, which reads its settings from the state directory, hang every checkout in a filter
/// whose command line holds `marker`.
fn hang_checkouts(state: &Path, marker: &str) -> Result<(), Box<dyn Error>> {
    let attributes = state.join("attributes");
    fs::write(&attributes, "* filter=hang\n")?;
    let filter = format!("sh -c 'sleep 300; true' {marker}");
    fs::write(
        state.join(".gitconfig"),
        format!(
            "[core]\n\tattributesFile = {}\n[filter \"hang\"]\n\trequired = true\n\tsmudge = \"{filter}\"\n",
            attributes.display()
        ),
    )?;
    Ok(())
}

/// Every process of the hung clone: git, whose command line names the state directory, and the
/// filter, whose command line holds the marker.
fn clone_processes(state: &Path, marker: &str) -> Result<(usize, usize), Box<dyn Error>> {
    let git = format!("{}/ws/", state.display());
    Ok((marked(&git)?.len(), marked(marker)?.len()))
}

/// How many clones are on record under `state`.
fn on_record(state: &Path) -> Result<usize, Box<dyn Error>> {
    Ok(fs::read_dir(state.join("clones"))?.count())
}

#[test]
fn an_executor_that_dies_during_a_clone_leaves_no_git_and_no_filter() -> TestResult {
    for signal in ["-KILL", "-INT"] {
        let (state, origin) = fixture()?;
        let scratch = TempDir::new()?;
        let own_name = scratch.path().file_name().ok_or("a scratch name")?;
        let marker = format!("larry-hung-filter-{}", own_name.to_string_lossy());
        let _filter = Strays(marker.clone());
        let _git = Strays(format!("{}/ws/", state.path().display()));
        let trivial = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
        let ledger = state.path().join("executor.db");

        hang_checkouts(state.path(), &marker)?;
        let mut larry = spawn_exec(Some(state.path()), None, &trivial)?;
        await_until("the clone's filter", PATIENCE, || {
            Ok((!marked(&marker)?.is_empty()).then_some(()))
        })?;
        assert_eq!(on_record(state.path())?, 1, "{signal}: the clone's record");
        assert_eq!(ledger_rows(&ledger)?, 0, "{signal}: read as a command");

        // Git has read its settings, so only the clone already running hangs.
        fs::remove_file(state.path().join(".gitconfig"))?;
        report_of(&run_exec(state.path(), &trivial, None)?)?;
        let (git, filter) = clone_processes(state.path(), &marker)?;
        assert!(git > 0 && filter > 0, "{signal}: a live run's clone ended");
        assert!(larry.try_wait()?.is_none(), "{signal}: the live run ended");

        let sent = Command::new("kill")
            .args([signal, &larry.id().to_string()])
            .status()?;
        assert!(sent.success(), "kill {signal}");
        assert!(!larry.wait()?.success(), "{signal}: the executor died");
        let (git, filter) = clone_processes(state.path(), &marker)?;
        assert!(git > 0 && filter > 0, "{signal}: nothing was left to end");

        let next = report_of(&run_exec(state.path(), &trivial, None)?)?;
        assert_eq!(
            clone_processes(state.path(), &marker)?,
            (0, 0),
            "{signal}: git and its filter outlived the next start"
        );
        assert_eq!(on_record(state.path())?, 0, "{signal}: a record stays");
        assert_eq!(ledger_rows(&ledger)?, 0, "{signal}: a command's row");
        let results = next.get("results").and_then(|value| value.as_array());
        assert_eq!(results.map(Vec::len), Some(1), "{signal}: only its own");
    }
    Ok(())
}
