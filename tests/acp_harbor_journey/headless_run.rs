//! Journeys against the shipped `larry run`, the headless door another product embeds
//! (larry#882, ADR 0241): one JSON line per event on stdout, each approval read as one line
//! on stdin, the sealed report last. Every case runs the real process in the confined
//! workspace against the seeded mock model, so no test makes a paid model call.
//!
//! Source: the Agent Client Protocol's stop reasons and permission flow, which the same
//! session observer feeds (ADR 0035), and JSON Lines (one JSON value per line).
//! Requirement proved: an approved command runs and its change reaches the folder only on
//! a `y` to the hand-off; a declined command and end of input run nothing; an empty
//! instruction is refused before any model call.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use lgwks_std::json::{self, Value};

use super::TestResult;
use crate::acp_session::scripted;
use crate::json_at::At;
use crate::mock_model::{self, Handle};
use crate::origin::{TempDir, fixture};

/// What `larry run` needs: the confined workspace's scopes and the model.
const RUN_POLICY: &str = "file.read,file.write,process.spawn,model.invoke,net.egress";

/// Runs `larry run <args>` in `work` under `state` and `mock`, with `input` on stdin.
fn larry_run(
    state: &Path,
    work: &Path,
    mock: &Handle,
    args: &[&str],
    input: &str,
) -> TestResult<Output> {
    // The journal key lives under HOME, which must sit outside the state directory.
    let home = TempDir::new()?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .arg("run")
        .args(args)
        .current_dir(work)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env("LARRY_STATE_DIR", state)
        .env("LARRY_POLICY", RUN_POLICY)
        .env("LARRY_MODEL_URL", format!("http://{}/v1", mock.addr()))
        .env("LARRY_MODEL", "mock-model")
        .env("LARRY_MODEL_KEY", "run-key")
        .env("LARRY_MODEL_BACKOFF_MS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::coverage::forward(&mut command);
    let mut child = command.spawn()?;
    child
        .stdin
        .take()
        .ok_or("the child's stdin")?
        .write_all(input.as_bytes())?;
    Ok(child.wait_with_output()?)
}

/// Each stdout line, parsed.
fn lines(output: &Output) -> TestResult<Vec<Value>> {
    String::from_utf8(output.stdout.clone())?
        .lines()
        .map(|line| json::from_str::<Value>(line).map_err(Into::into))
        .collect()
}

/// The `event` names of `lines`, in order.
fn events(lines: &[Value]) -> Vec<&str> {
    lines
        .iter()
        .filter_map(|line| line.get("event").and_then(Value::as_str))
        .collect()
}

/// An approved command, a declined command, then done: the person sees each ask and step
/// as a JSON line, the declined command never runs, and the change reaches the folder only
/// on the `y` to the hand-off; the run exits 0 on `end_turn` with the sealed report last.
#[test]
fn a_headless_run_asks_each_step_on_stdin_and_hands_the_change_back() -> TestResult {
    let (state, work) = fixture()?;
    let replies = [
        r#"{"command":"printf hi > out.txt"}"#,
        r#"{"command":"printf no > declined.txt"}"#,
        r#"{"done":"wrote out.txt"}"#,
    ];
    let output = mock_model::run(scripted(7, &replies), |mock| -> TestResult<Output> {
        larry_run(
            state.path(),
            work.path(),
            mock,
            &["write out.txt"],
            "y\nn\ny\n",
        )
    })?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    let seen = lines(&output)?;
    let all = events(&seen);
    assert_eq!(
        all.iter().filter(|event| **event == "drafted").count(),
        3,
        "each streamed reply is heard as it lands: {seen:?}"
    );
    let steps: Vec<&str> = all
        .into_iter()
        .filter(|event| *event != "drafted")
        .collect();
    assert_eq!(
        steps,
        [
            "approve", "started", "finished", "approve", "message", "apply", "handed"
        ],
        "{seen:?}"
    );
    let last = seen.last().ok_or("a last line")?;
    assert_eq!(*last.at("/stop")?, "end_turn", "{last}");
    assert_eq!(*last.at("/report/session/commands")?, 1, "{last}");
    assert_eq!(fs::read_to_string(work.path().join("out.txt"))?, "hi");
    assert!(
        !work.path().join("declined.txt").exists(),
        "a no runs nothing"
    );
    Ok(())
}

/// End of input declines every ask and discards the change: nothing reaches the folder.
#[test]
fn end_of_input_declines_and_discards() -> TestResult {
    let (state, work) = fixture()?;
    let replies = [
        r#"{"command":"printf hi > out.txt"}"#,
        r#"{"done":"nothing ran"}"#,
    ];
    let output = mock_model::run(scripted(8, &replies), |mock| -> TestResult<Output> {
        larry_run(state.path(), work.path(), mock, &["write out.txt"], "")
    })?;
    let seen = lines(&output)?;
    assert!(!events(&seen).contains(&"started"), "{seen:?}");
    assert!(
        !work.path().join("out.txt").exists(),
        "nothing reached the folder"
    );
    let last = seen.last().ok_or("a last line")?;
    assert_eq!(*last.at("/report/session/commands")?, 0, "{last}");
    assert!(last.at("/refusal")?.is_null(), "{last}");
    Ok(())
}

/// Three replies the session cannot read stop it as a refusal: the last line names the stop
/// and its reason, nothing runs, and the exit is 1.
#[test]
fn three_unreadable_replies_end_as_a_refusal_with_its_reason() -> TestResult {
    let (state, work) = fixture()?;
    let replies = ["not json", "still not json", "never json"];
    let output = mock_model::run(scripted(10, &replies), |mock| -> TestResult<Output> {
        larry_run(
            state.path(),
            work.path(),
            mock,
            &["write out.txt"],
            "y\ny\ny\n",
        )
    })?;
    assert_eq!(output.status.code(), Some(1));
    let seen = lines(&output)?;
    assert!(!events(&seen).contains(&"approve"), "{seen:?}");
    let last = seen.last().ok_or("a last line")?;
    assert_eq!(*last.at("/stop")?, "refusal", "{last}");
    let reason = last.at("/refusal")?.as_str().ok_or("a refusal reason")?;
    assert!(!reason.is_empty(), "{last}");
    Ok(())
}

/// An empty instruction is refused before any model call, exit 1, nothing on stdout.
#[test]
fn an_empty_instruction_is_refused_before_the_model() -> TestResult {
    let (state, work) = fixture()?;
    let (output, served) = mock_model::run(scripted(9, &[]), |mock| -> TestResult<_> {
        Ok((
            larry_run(state.path(), work.path(), mock, &["  "], "")?,
            mock.served(),
        ))
    })?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(served, 0, "no model call");
    assert!(String::from_utf8_lossy(&output.stderr).contains("the instruction is empty"));
    Ok(())
}
