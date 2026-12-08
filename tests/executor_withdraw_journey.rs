//! Journeys for a person withdrawing a running task from outside it (larry#772, ADR
//! 0221), on the shipped binary: `larry exec` runs in one process and `larry withdraw` in another, over one
//! state directory.
//!
//! Source: POSIX process groups and signals (the running command's whole group dies) and the
//! Cell 04 effect protocol (no intent is dispatched once its authority is withdrawn).

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/deadline.rs"]
mod deadline;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
#[path = "support/origin.rs"]
mod origin;
#[path = "support/sealed_report.rs"]
mod sealed_report;

use deadline::{await_fifo_writer, await_group_exit};
use larry_cli::{spawn_larry_args, stderr_of};
use larry_guard::Larry;
use lgwks_std::json::{self, Value};
use origin::{TempDir, fixture};
use sealed_report::{denial_lines, flag_of, report_of};

type TestResult = Result<(), Box<dyn Error>>;

/// A task whose first command marks the file and then blocks on the fifo, and whose second
/// command would mark it again.
struct Held {
    state: TempDir,
    _origin: TempDir,
    scratch: TempDir,
    task: String,
}

impl Held {
    fn new() -> Result<Self, Box<dyn Error>> {
        let (state, origin) = fixture()?;
        let scratch = TempDir::new()?;
        let made = Command::new("mkfifo")
            .arg(scratch.path().join("hold"))
            .status()?;
        assert!(made.success(), "mkfifo must succeed");
        let (marker, hold) = (scratch.path().join("ran"), scratch.path().join("hold"));
        let task = format!(
            r#"{{"repo":"{}","base":"HEAD","idempotency_key":"held","acceptance":[["sh","-c","echo first >> {marker}; cat < {hold}"],["sh","-c","echo second >> {marker}"]]}}"#,
            origin.path().display(),
            marker = marker.display(),
            hold = hold.display(),
        );
        Ok(Self {
            state,
            _origin: origin,
            scratch,
            task,
        })
    }

    fn hold(&self) -> PathBuf {
        self.scratch.path().join("hold")
    }

    /// Every line the commands wrote, which outlives the run's workspace.
    fn marker(&self) -> Result<String, Box<dyn Error>> {
        Ok(fs::read_to_string(self.scratch.path().join("ran"))?)
    }

    /// `larry exec` of the task. The command timeout only bounds a failing run.
    fn exec(&self) -> Result<Larry, Box<dyn Error>> {
        let env = [
            ("LARRY_STATE_DIR", self.state.path().as_os_str()),
            ("LARRY_EXEC_OPEN", OsStr::new("1")),
            ("LARRY_EXEC_TIMEOUT_MS", OsStr::new("60000")),
        ];
        spawn_larry_args(&["exec"], &env, self.task.as_bytes())
    }
}

/// `larry withdraw <words>` over `state`, as `tenant` when one is named.
fn withdraw(state: &Path, tenant: Option<&str>, words: &[&str]) -> Result<Output, Box<dyn Error>> {
    let mut args = vec!["withdraw"];
    args.extend_from_slice(words);
    let mut env = vec![("LARRY_STATE_DIR", state.as_os_str())];
    if let Some(name) = tenant {
        env.push(("LARRY_TENANT", OsStr::new(name)));
    }
    Ok(spawn_larry_args(&args, &env, b"")?.wait_with_output()?)
}

/// The ids `larry withdraw` lists as running for `tenant`.
fn running(state: &Path, tenant: Option<&str>) -> Result<Vec<String>, Box<dyn Error>> {
    let output = withdraw(state, tenant, &[])?;
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
    let listed = json::from_str::<Value>(&String::from_utf8_lossy(&output.stdout))?;
    let rows = listed
        .get("running")
        .and_then(Value::as_array)
        .ok_or("the list names the running tasks")?;
    rows.iter()
        .map(|row| {
            row.get("task_id")
                .and_then(Value::as_str)
                .map(String::from)
                .ok_or_else(|| "a listed task has an id".into())
        })
        .collect()
}

/// The refusal of a withdrawal that names no running task of its tenant.
fn assert_not_running(output: &Output) {
    let stderr = stderr_of(output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains("not running"), "{stderr}");
}

/// A withdrawal while the first command runs kills that command's group, spawns no later
/// command and seals a rejected receipt that says withdrawn. Another tenant sees nothing and
/// withdraws nothing, and the keyed retry answers the same receipt without running again.
#[test]
fn a_withdrawn_task_spawns_no_later_command() -> TestResult {
    let held = Held::new()?;
    let state = held.state.path();
    let child = held.exec()?;
    // The command holds the fifo once this returns, and stays blocked while the end is held.
    let blocked = await_fifo_writer(&held.hold())?;

    let listed = running(state, None)?;
    assert_eq!(listed.len(), 1, "one task runs: {listed:?}");
    let id = listed.first().ok_or("a running task")?.clone();
    assert_eq!(running(state, Some("neighbour"))?, Vec::<String>::new());
    assert_not_running(&withdraw(state, Some("neighbour"), &[&id])?);

    let asked = withdraw(state, None, &[&id])?;
    assert_eq!(asked.status.code(), Some(0), "{}", stderr_of(&asked));
    let said = json::from_str::<Value>(&String::from_utf8_lossy(&asked.stdout))?;
    assert_eq!(
        said.get("withdrawn").and_then(Value::as_str),
        Some(id.as_str())
    );

    let output = child.wait_with_output()?;
    drop(blocked);
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(2), "{report}");
    assert!(!flag_of(&report, "accepted")?, "{report}");
    assert_eq!(
        report.get("task_id").and_then(Value::as_str),
        Some(id.as_str()),
        "{report}"
    );
    let results = report
        .get("results")
        .and_then(Value::as_array)
        .ok_or("results")?;
    assert_eq!(results.len(), 1, "one command ran: {report}");
    let first = results.first().ok_or("the first result")?;
    assert!(flag_of(first, "interrupted")?, "{report}");
    assert!(!flag_of(first, "timed_out")?, "{report}");
    assert!(
        denial_lines(&report)?
            .iter()
            .any(|line| line.contains("withdrawn")),
        "the receipt says withdrawn: {report}"
    );
    assert_eq!(held.marker()?, "first\n", "no later command spawned");
    let pgid = first.get("pgid").and_then(Value::as_i64).ok_or("pgid")?;
    await_group_exit(i32::try_from(pgid)?)?;

    let verified = spawn_larry_args(
        &["verify"],
        &[("LARRY_STATE_DIR", state.as_os_str())],
        &output.stdout,
    )?
    .wait_with_output()?;
    assert_eq!(verified.status.code(), Some(2), "{}", stderr_of(&verified));

    // A restart of the same keyed request answers the kept receipt and runs nothing.
    let again = held.exec()?.wait_with_output()?;
    assert_eq!(again.stdout, output.stdout, "the same receipt");
    assert_eq!(held.marker()?, "first\n", "the retry ran nothing");
    assert_eq!(running(state, None)?, Vec::<String>::new());
    assert_not_running(&withdraw(state, None, &[&id])?);
    Ok(())
}

/// A run whose executor was killed is not running: it is not listed, a withdrawal of it is
/// refused, and the keyed retry runs nothing.
#[test]
fn a_killed_run_is_not_running_and_is_never_resumed() -> TestResult {
    let held = Held::new()?;
    let state = held.state.path();
    let mut child = held.exec()?;
    let blocked = await_fifo_writer(&held.hold())?;
    let listed = running(state, None)?;
    let id = listed.first().ok_or("a running task")?.clone();
    child.kill()?;
    child.wait()?;

    assert_eq!(running(state, None)?, Vec::<String>::new());
    assert_not_running(&withdraw(state, None, &[&id])?);
    let again = held.exec()?.wait_with_output()?;
    drop(blocked);
    let report = report_of(&again)?;
    assert_eq!(again.status.code(), Some(2), "{report}");
    assert_eq!(held.marker()?, "first\n", "the retry ran nothing");
    Ok(())
}

/// A state directory nothing ran in lists nothing, refuses a withdrawal and stays empty; a
/// second word is refused.
#[test]
fn a_withdrawal_never_creates_a_store() -> TestResult {
    let state = TempDir::new()?;
    assert_eq!(running(state.path(), None)?, Vec::<String>::new());
    assert_not_running(&withdraw(state.path(), None, &["nothing"])?);
    assert!(!state.path().join("executor.db").exists(), "no store");
    let two = withdraw(state.path(), None, &["a", "b"])?;
    assert_eq!(two.status.code(), Some(1), "{}", stderr_of(&two));
    Ok(())
}
