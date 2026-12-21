//! Journeys against the shipped `larry acp` binary as its raw stdio client
//! (larry#338).
//!
//! Source: the Agent Client Protocol v1 stdio transport (initialize,
//! session/new, session/prompt, session/cancel). Requirement proved: a client
//! that dies mid-prompt stops the session, so no further model call or command
//! runs; a queued second prompt never clears the running prompt's cancel.
//! Every case runs the real process against the seeded mock model, so no test
//! makes a paid model call.

use std::ffi::OsStr;
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::thread;

use lgwks_std::json::{self, Value, json};

use super::TestResult;
use super::WAITS;
use super::acp_agent::{cancel, kinds, prompt};
use super::acp_session::{SESSION_POLICY, agent, operator, scripted};
use crate::deadline::PATIENCE;
use crate::json_at::At;
use crate::larry_child;
use crate::mock_model;
use crate::origin::fixture;

/// Writes one protocol message as its line and flushes it.
fn send_line(out: &mut impl Write, message: &Value) -> TestResult {
    out.write_all(format!("{message}\n").as_bytes())?;
    Ok(out.flush()?)
}

/// Reads one protocol message from `input`.
fn recv_line(input: &mut impl BufRead) -> TestResult<Value> {
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Err("larry acp closed its output".into());
    }
    Ok(json::from_str(&line)?)
}

/// A client that dies mid-prompt stops the session (larry#338): closing its output
/// makes the next reply a write fault, which cancels every live session, so the
/// running command is killed and no further model call or command runs.
#[test]
fn a_client_that_dies_mid_prompt_stops_the_session() -> TestResult {
    let (state, work) = fixture()?;
    let replies = [
        WAITS,
        r#"{"command":"touch after.txt"}"#,
        r#"{"done":"finished"}"#,
    ];
    mock_model::run(scripted(53, &replies), |mock| -> TestResult {
        let env = operator(state.path(), mock, Some(SESSION_POLICY));
        let pairs: Vec<(&str, &OsStr)> = env
            .iter()
            .map(|pair| (pair.0, pair.1.as_os_str()))
            .collect();
        let (mut child, mut stdin, mut out) = larry_child::start("acp", &pairs, Stdio::null())?;
        let pid = child.id().to_string();
        thread::scope(|scope| -> TestResult {
            // A failure deadline on the raw pipe: an agent that answers nothing is killed inside
            // PATIENCE, so the read ends on a closed pipe instead of holding the mutation shard
            // to its 300 s bound (larry#960, PR #968). The pipe stays this test's own, so the
            // client's death below still closes it at once.
            let (read, ended) = sync_channel::<()>(1);
            let watchdog = scope.spawn(move || match ended.recv_timeout(PATIENCE) {
                Err(RecvTimeoutError::Timeout) => {
                    Command::new("kill").args(["-9", &pid]).status().map(|_| ())
                }
                Ok(()) | Err(RecvTimeoutError::Disconnected) => Ok(()),
            });
            let first_command = first_command(&mut stdin, &mut out, work.path());
            drop(read);
            watchdog
                .join()
                .map_err(|panic| format!("the watchdog panicked: {panic:?}"))??;
            first_command
        })?;
        // The client dies: its reply stream is closed, so the next update is a write
        // fault, and its input ends here too.
        drop(out);
        drop(stdin);
        child.wait()?;
        assert_eq!(mock.served(), 1, "no model call after the client died");
        assert!(
            !work.path().join("after.txt").exists(),
            "no command after the client died"
        );
        Ok(())
    })
}

/// Opens a session in `work` and prompts it, then reads the prompt's updates, allowing each
/// ask once, up to its first command's `tool_call`.
fn first_command(stdin: &mut impl Write, out: &mut impl BufRead, work: &Path) -> TestResult {
    send_line(
        stdin,
        &json!({"jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"protocolVersion":1}}),
    )?;
    assert_eq!(
        *recv_line(out)?.at("/result/protocolVersion")?,
        1,
        "version 1"
    );
    send_line(
        stdin,
        &json!({"jsonrpc":"2.0","id":1,"method":"session/new",
            "params":{"cwd":work.to_string_lossy(),"mcpServers":[]}}),
    )?;
    let opened = recv_line(out)?;
    let session = opened
        .member("/result/sessionId")
        .and_then(Value::as_str)
        .ok_or("session/new names its session")?;
    send_line(stdin, &prompt(2, session, "wait"))?;
    loop {
        let update = recv_line(out)?;
        // Anything but a request or a notification ends the prompt before its first
        // command, so no later line will come to end this wait.
        if update.get("method").is_none() {
            return Err(format!("the prompt ended before its first command: {update}").into());
        }
        if update.get("method").and_then(Value::as_str) == Some("session/request_permission") {
            send_line(
                stdin,
                &json!({"jsonrpc":"2.0","id":update.at("/id")?,
                "result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}}),
            )?;
        }
        if update
            .member("/params/update/sessionUpdate")
            .and_then(Value::as_str)
            == Some("tool_call")
        {
            return Ok(());
        }
    }
}

/// A queued second prompt never clears the running prompt's cancel (larry#338): a
/// cancel binds to the prompt it follows, so the running session still stops.
#[test]
fn a_queued_prompt_does_not_clear_the_running_prompts_cancel() -> TestResult {
    let (state, work) = fixture()?;
    let replies = [
        WAITS,
        r#"{"command":"touch after.txt"}"#,
        r#"{"done":"A done"}"#,
    ];
    mock_model::run(scripted(59, &replies), |mock| -> TestResult {
        let mut console = agent(state.path(), mock, Some(SESSION_POLICY))?;
        let handle = console.open(work.path())?;
        console.send(&prompt(2, &handle, "wait"))?;
        let first = console.recv()?;
        assert_eq!(
            *first.at("/params/update/sessionUpdate")?,
            "tool_call",
            "running"
        );
        // The cancel is meant for the running prompt.
        console.send(&cancel(&handle))?;
        // A second prompt for the same session queues behind it. Numbering it must
        // not clear the running prompt's cancel.
        console.send(&json!({"jsonrpc":"2.0","id":3,"method":"session/prompt",
            "params":{"sessionId":handle,"prompt":[]}}))?;
        // A cancel for a session this process never opened is read after the queued
        // prompt, so its log line proves the reader has numbered the queued prompt.
        console.send(&cancel("sentinel"))?;
        console.logged("session sentinel cancel requested")?;
        let (seen, reply) = console.until(&json!(2))?;
        assert_eq!(mock.served(), 1, "the queued prompt made no model call");
        assert_eq!(*reply.at("/result/stopReason")?, "cancelled", "{reply}");
        assert_eq!(
            kinds(&seen),
            ["tool_call_update"],
            "the running command ends"
        );
        assert!(
            !work.path().join("after.txt").exists(),
            "no command after the cancel"
        );
        assert_eq!(console.finish()?, Some(0), "end of input is a clean exit");
        Ok(())
    })
}
