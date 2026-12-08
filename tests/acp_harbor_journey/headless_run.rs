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
use std::io::{BufRead, BufReader, Write};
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

/// `larry <args>` in `work` under `state` and `mock`, its journal key beside the
/// state directory (larry#913), every stream piped.
fn larry(
    state: &Path,
    work: &Path,
    mock: &Handle,
    home: &Path,
    args: &[&str],
) -> TestResult<Command> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .args(args)
        .current_dir(work)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("LARRY_STATE_DIR", state)
        .env("LARRY_POLICY", RUN_POLICY)
        .env("LARRY_MODEL_URL", format!("http://{}/v1", mock.addr()))
        .env("LARRY_MODEL", "mock-model")
        .env("LARRY_MODEL_KEY", "run-key")
        .env("LARRY_MODEL_BACKOFF_MS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::journal_key::keyed_command(&mut command, &[("LARRY_STATE_DIR", state.as_os_str())])?;
    crate::coverage::forward(&mut command);
    Ok(command)
}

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
    let mut command = larry(state, work, mock, home.path(), &["run"])?;
    command.args(args);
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

/// A `larry run` killed with SIGKILL while it asks its second step leaves the checkpoint of
/// the first (larry#886): `larry task` lists it with the copy's base commit and tree, and
/// `larry task <id>` shows the step that ran and its exit status. Nothing reached the folder.
/// Source: SIGKILL cannot be caught (POSIX `signal.h`), so only what was durable before it
/// survives.
#[test]
fn a_run_killed_at_its_second_ask_leaves_the_checkpoint_of_the_first() -> TestResult {
    let (state, work) = fixture()?;
    let replies = [
        r#"{"command":"printf hi > out.txt"}"#,
        r#"{"command":"printf two > two.txt"}"#,
        r#"{"done":"never reached"}"#,
    ];
    let home = TempDir::new()?;
    mock_model::run(scripted(11, &replies), |mock| -> TestResult {
        let mut command = larry(
            state.path(),
            work.path(),
            mock,
            home.path(),
            &["run", "two"],
        )?;
        let mut child = command.spawn()?;
        let mut answers = child.stdin.take().ok_or("the child's stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("the child's stdout")?);
        let mut asked = 0_usize;
        for line in stdout.lines() {
            let line: Value = json::from_str(&line?)?;
            if line.get("event").and_then(Value::as_str) != Some("approve") {
                continue;
            }
            asked = asked.saturating_add(1);
            if asked == 2 {
                break;
            }
            answers.write_all(b"y\n")?;
            answers.flush()?;
        }
        assert_eq!(asked, 2, "the run asked its second step");
        child.kill()?;
        child.wait()?;
        Ok(())
    })?;
    let task = |args: &[&str]| -> TestResult<Value> {
        mock_model::run(scripted(12, &[]), |mock| -> TestResult<Value> {
            let mut args = args.to_vec();
            args.insert(0, "task");
            let output = larry(state.path(), work.path(), mock, home.path(), &args)?.output()?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(0), "{stderr}");
            Ok(json::from_str(String::from_utf8(output.stdout)?.trim())?)
        })
    };
    let listed = task(&[])?;
    let held = listed.at("/checkpoints")?.as_array().ok_or("a list")?;
    assert_eq!(held.len(), 1, "{listed}");
    let row = held.first().ok_or("one checkpoint")?;
    assert_eq!(*row.at("/step")?, 1, "{row}");
    for name in ["/base", "/tree"] {
        let id = row.at(name)?.as_str().ok_or("a git id")?;
        assert!(
            id.len() == 40 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{name}: {row}"
        );
    }
    let task_id = row.at("/task_id")?.as_str().ok_or("a task id")?;
    let whole = task(&[task_id])?;
    let answer = whole.at("/state/conversation/exchanges/0/answers/0")?;
    assert_eq!(*answer.at("/command")?, "printf hi > out.txt", "{whole}");
    assert_eq!(*answer.at("/status")?, "exit status 0", "{whole}");
    assert!(
        !work.path().join("out.txt").exists(),
        "nothing reached the folder"
    );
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
