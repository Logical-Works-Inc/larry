//! A module of `serve_journey`: a Continue issued to the shipped `larry serve` reaches
//! the shared coordinator (larry#484, ADR 0258).
//!
//! Source: RFC 9110 sections 15.5.1 (400), 15.5.5 (404), 15.5.10 (409), RFC 6750 section
//! 3 (a wrong bearer is 401) and the Idempotent Receiver pattern (a retry keeps its
//! identity and its answer). Requirement proved: the board the host answers is the
//! tenant's live work, a Continue of it is validated, retained and answered
//! `awaiting_dependency` by the coordinator behind the route, the same identity replays
//! without a second dispatch, reusing that identity for other content is refused, and a
//! stranger's key reads nothing.

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;

use crate::deadline::await_fifo_writer;
use crate::larry_cli::{spawn_larry_args, stderr_of};
use crate::larry_guard::Larry;
use lgwks_std::json::{self, Value, json};

use super::TestResult;
use super::origin::{TempDir, fixture};
use super::serve_cli::{Serving, exchange, fresh_state_dir, get, issue_key};

/// The workspace route of the `acme` tenant.
const BOARD: &str = "/t/acme/workspace";

/// A task whose first command marks the file and then blocks on the fifo, run by
/// `larry exec` as `acme` over the host's state directory.
struct Running {
    scratch: TempDir,
    _origin: TempDir,
    task: String,
}

impl Running {
    fn new() -> Result<Self, Box<dyn Error>> {
        let (_, origin) = fixture()?;
        let scratch = TempDir::new()?;
        let made = Command::new("mkfifo")
            .arg(scratch.path().join("hold"))
            .status()?;
        assert!(made.success(), "mkfifo must succeed");
        let (marker, hold) = (scratch.path().join("ran"), scratch.path().join("hold"));
        let step = format!("echo ran > {}; cat < {}", marker.display(), hold.display());
        let task = json!({
            "repo": origin.path().display().to_string(),
            "base": "HEAD",
            "idempotency_key": "held",
            "acceptance": [["sh", "-c", step]],
        })
        .to_string();
        Ok(Self {
            scratch,
            _origin: origin,
            task,
        })
    }

    fn hold(&self) -> PathBuf {
        self.scratch.path().join("hold")
    }

    fn marker(&self) -> Result<String, Box<dyn Error>> {
        fs::read_to_string(self.scratch.path().join("ran"))
            .map_err(|cause| format!("the marker is unreadable: {cause}").into())
    }

    /// Starts `larry exec` of the task as `acme` over `state`.
    fn exec(&self, state: &std::path::Path) -> Result<Larry, Box<dyn Error>> {
        let env = [
            ("LARRY_STATE_DIR", state.as_os_str()),
            ("LARRY_TENANT", OsStr::new("acme")),
            ("LARRY_EXEC_OPEN", OsStr::new("1")),
            ("LARRY_EXEC_TIMEOUT_MS", OsStr::new("60000")),
        ];
        spawn_larry_args(&["exec"], &env, self.task.as_bytes())
    }
}

/// The board `addr` answers `key` with: its revision and its rows, each a JSON object.
fn board(addr: SocketAddr, key: &str) -> Result<(u64, Vec<Value>), Box<dyn Error>> {
    let (status, body) = get(addr, BOARD, Some(key))?;
    assert_eq!(status, 200, "the board answers: {body}");
    let said: Value = json::from_str(&body)?;
    let revision = said
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or("the board names its revision")?;
    let work = said
        .get("work")
        .and_then(Value::as_array)
        .ok_or("the board lists work")?
        .clone();
    Ok((revision, work))
}

/// Posts one continue ask and answers its status and body.
fn post(
    addr: SocketAddr,
    key: &str,
    task_id: &str,
    revision: u64,
) -> Result<(u16, String), Box<dyn Error>> {
    let ask = json!({ "task_id": task_id, "revision": revision }).to_string();
    exchange(addr, "POST", BOARD, ask.as_bytes(), Some(key))
}

/// A Continue over HTTP reaches the coordinator behind the route: the board shows the
/// live run, the continue is validated and answered, its identity replays once, other
/// content under it is refused, and an ended run leaves the board empty.
#[test]
fn a_workspace_continue_reaches_the_coordinator_over_http() -> TestResult {
    let state = fresh_state_dir()?;
    let running = Running::new()?;
    let run = running.exec(state.path())?;
    // The command holds the fifo once this returns, and the run's board row exists.
    let blocked = await_fifo_writer(&running.hold())?;

    let key = issue_key(state.path(), "acme")?;
    let dir = state.display().to_string();
    let serving = Serving::start(&[
        ("LARRY_SERVE_ADDR", "127.0.0.1:0"),
        ("LARRY_STATE_DIR", dir.as_str()),
    ])?;
    let addr = serving.addr();

    let (revision, work) = board(addr, &key)?;
    assert_eq!(work.len(), 1, "the live run is on the board: {work:?}");
    let row = work.first().ok_or("the board row")?;
    let task_id = row
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or("a board row names its task")?
        .to_owned();
    assert_eq!(
        row.get("withdrawing").and_then(Value::as_bool),
        Some(false),
        "the run is live, not withdrawing: {row}"
    );
    assert_eq!(
        row.get("state").and_then(Value::as_str),
        Some("Running"),
        "{row}"
    );
    assert!(
        row.get("run").and_then(Value::as_str).is_some(),
        "the row names the run's identity: {row}"
    );

    // The first continue: validated by the coordinator, answered by the absent owner.
    let (status, body) = post(addr, &key, &task_id, revision)?;
    assert_eq!(status, 200, "the continue is answered: {body}");
    let said: Value = json::from_str(&body)?;
    assert_eq!(
        said.get("outcome").and_then(Value::as_str),
        Some("awaiting_dependency"),
        "no owner is connected and nothing was admitted: {body}"
    );
    let identity = said
        .get("identity")
        .and_then(Value::as_str)
        .ok_or("the answer names the retained identity")?
        .to_owned();

    // The same ask is the same identity: the coordinator replays, it never redispatches.
    let (status, body) = post(addr, &key, &task_id, revision)?;
    assert_eq!(status, 200, "{body}");
    let replay: Value = json::from_str(&body)?;
    assert_eq!(
        replay.get("identity").and_then(Value::as_str),
        Some(identity.as_str()),
        "the retry keeps its identity: {body}"
    );

    // The same identity naming other content is refused by the coordinator itself.
    let (status, body) = post(addr, &key, &task_id, revision.saturating_add(1))?;
    assert_eq!(status, 409, "a reused identity is refused: {body}");
    assert!(
        body.contains("continue identity was reused with different content"),
        "the refusal names the reuse: {body}"
    );

    // A task the board does not hold is missing, not invented.
    let (status, _) = post(addr, &key, "no-such-task", revision)?;
    assert_eq!(status, 404, "an unknown task is missing");

    // A stale revision is refused before anything is retained.
    let (status, body) = post(addr, &key, &task_id, revision.saturating_add(7))?;
    assert_eq!(status, 409, "a stale revision is refused: {body}");

    // Another tenant's key reads no board and answers no continue.
    let beta = issue_key(state.path(), "beta")?;
    assert_eq!(get(addr, BOARD, Some(&beta))?.0, 401);
    let (status, _) = post(addr, &beta, &task_id, revision)?;
    assert_eq!(status, 401, "another tenant's key answers nothing");

    stop(addr, &key, serving, run, blocked, &running)?;
    Ok(())
}

/// Lets the run finish, sees the board empty, and stops the host clean.
fn stop(
    addr: SocketAddr,
    key: &str,
    mut serving: Serving,
    run: Larry,
    blocked: fs::File,
    running: &Running,
) -> Result<(), Box<dyn Error>> {
    drop(blocked);
    let output = run.wait_with_output()?;
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
    assert_eq!(running.marker()?, "ran\n", "the task's command ran");
    let (_, work) = board(addr, key)?;
    assert_eq!(work.len(), 0, "an ended run leaves the board: {work:?}");
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "the host stops clean: {stderr}");
    Ok(())
}
