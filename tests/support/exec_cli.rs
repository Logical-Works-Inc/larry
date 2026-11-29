//! Fixtures for the journeys that drive the shipped `larry exec`, `larry verify`
//! and `larry key` commands (larry#85, larry#86): a temp state directory, an
//! origin repository, the child process with a cleared environment, and the
//! readers of its sealed JSON report. Both `tests/executor_journey.rs` and
//! `tests/receipt_journey.rs` call every helper here. The temp directory and
//! the origin repository live in `tests/support/origin.rs`, shared with the
//! MCP journey (larry#123).

use std::error::Error;
use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use lgwks_deps::storefront::rusqlite::{Connection, OpenFlags};
use lgwks_std::json::Value;

use crate::larry_guard::Larry;

/// What every test here returns.
pub(crate) type TestResult = Result<(), Box<dyn Error>>;

#[path = "deadline.rs"]
pub(crate) mod deadline;

#[path = "origin.rs"]
mod origin;
pub(crate) use origin::{TempDir, fixture};

#[path = "larry_cli.rs"]
mod larry_cli;
pub(crate) use larry_cli::{spawn_larry_args, stderr_of};
#[path = "sealed_report.rs"]
mod sealed_report;
pub(crate) use sealed_report::{denial_lines, flag_of, report_of};

/// Creates a named pipe at `path`.
pub(crate) fn make_fifo(path: &Path) -> Result<(), Box<dyn Error>> {
    let status = Command::new("mkfifo").arg(path).status()?;
    assert!(status.success(), "mkfifo {} must succeed", path.display());
    Ok(())
}

/// A task document naming `repo`, `base` and the acceptance commands as raw JSON.
pub(crate) fn task_json(repo: &Path, base: &str, acceptance: &str) -> String {
    format!(
        r#"{{"repo":"{}","base":"{}","acceptance":{}}}"#,
        repo.display(),
        base,
        acceptance
    )
}

/// Starts `larry exec` with a cleared environment, pipes `task` in and closes stdin.
/// `state` sets `LARRY_STATE_DIR` when given; `timeout_ms` sets the command timeout.
pub(crate) fn spawn_exec(
    state: Option<&Path>,
    timeout_ms: Option<u64>,
    task: &str,
) -> Result<Larry, Box<dyn Error>> {
    spawn_exec_in(state, timeout_ms, task, &[])
}

/// [`spawn_exec`] with the `extra` variables set too: a journey names there the read grant or
/// the operator's opt-out its command needs (larry#498).
pub(crate) fn spawn_exec_in(
    state: Option<&Path>,
    timeout_ms: Option<u64>,
    task: &str,
    extra: &[(&str, &str)],
) -> Result<Larry, Box<dyn Error>> {
    let timeout = timeout_ms.map(|ms| ms.to_string());
    let mut env: Vec<(&str, &OsStr)> = extra
        .iter()
        .map(|&(name, value)| (name, OsStr::new(value)))
        .collect();
    if let Some(dir) = state {
        env.push(("LARRY_STATE_DIR", dir.as_os_str()));
    }
    if let Some(ref ms) = timeout {
        env.push(("LARRY_EXEC_TIMEOUT_MS", OsStr::new(ms)));
    }
    spawn_larry_args(&["exec"], &env, task.as_bytes())
}

/// Runs `larry exec` to its end with `task` on stdin and returns its output.
pub(crate) fn run_exec(
    state: &Path,
    task: &str,
    timeout_ms: Option<u64>,
) -> Result<Output, Box<dyn Error>> {
    Ok(spawn_exec(Some(state), timeout_ms, task)?.wait_with_output()?)
}

/// The member `key` of `value` as text.
pub(crate) fn text_of<'a>(value: &'a Value, key: &str) -> Result<&'a str, Box<dyn Error>> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("report member {key} is not text").into())
}

/// The member `key` of `value` as an integer.
pub(crate) fn number_of(value: &Value, key: &str) -> Result<i64, Box<dyn Error>> {
    value
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("report member {key} is not an integer").into())
}

/// The `index`-th entry of the report's `results` array.
pub(crate) fn result_at(report: &Value, index: usize) -> Result<&Value, Box<dyn Error>> {
    report
        .get("results")
        .and_then(Value::as_array)
        .and_then(|items| items.get(index))
        .ok_or_else(|| format!("report has no results[{index}]").into())
}

/// Asserts a typed refusal: exit 1, exactly one stderr line, and `needle` named in it.
pub(crate) fn assert_refused(output: &Output, needle: &str) {
    let stderr = stderr_of(output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a refusal must exit 1; stderr: {stderr:?}"
    );
    assert_eq!(
        stderr.lines().count(),
        1,
        "a refusal must print exactly one stderr line, got {stderr:?}"
    );
    assert!(
        stderr.contains(needle),
        "stderr {stderr:?} must name {needle}"
    );
}

/// The sample at percentile `per_cent` of `sorted`, nearest rank; zero when empty.
pub(crate) fn percentile(sorted: &[Duration], per_cent: usize) -> Duration {
    let rank = sorted.len().saturating_mul(per_cent).div_ceil(100);
    match sorted.get(rank.saturating_sub(1)) {
        Some(&sample) => sample,
        None => Duration::ZERO,
    }
}

/// A duration in fractional milliseconds.
pub(crate) fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Opens the executor's ledger read-only and waits for a live group to be recorded, within one
/// failure deadline; returns that group's pid. The row appears as the executor inserts it, so
/// the wait is on the row and its deadline only bounds a failure; a read refused because the
/// writer holds the lock is answered again inside that deadline (larry#268, larry#294).
pub(crate) fn live_group_pid(db: &Path) -> Result<i32, Box<dyn Error>> {
    let connection = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    live_group_pid_through(
        "a live group was recorded in the ledger",
        || match connection.query_row("SELECT pid FROM live_groups", [], |row| {
            row.get::<_, i64>(0)
        }) {
            Ok(pid) => Ok(Some(i32::try_from(pid)?)),
            Err(lgwks_deps::storefront::rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(cause) => Err(cause.into()),
        },
    )
}

/// [`live_group_pid`]'s rule over one reader, the one rule
/// `tests/executor_journey.rs`'s busy-ledger sim drives too: a missing row is the wait, every
/// other refusal is retried inside [`deadline::PATIENCE`] and the last cause is reported when it
/// passes, because a `SQLITE_BUSY` while the writer holds the lock is the wait's own condition
/// (larry#294).
pub(crate) fn live_group_pid_through(
    what: &str,
    read: impl FnMut() -> Result<Option<i32>, Box<dyn Error>>,
) -> Result<i32, Box<dyn Error>> {
    deadline::await_retrying(what, deadline::PATIENCE, read)
}
