//! Journeys through the shipped `larry acp`: each step and the apply of a session's change are
//! each their own effect (larry#771, ADR 0201), so a withdrawal named for one stops it and
//! everything after it. Source: OWASP ASVS 4.0.3 section 4.2.1 (access control enforced at the
//! action's boundary) and CWE-367 (a check made once is stale at the later use).

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

use lgwks_std::json::{self, Value, json};

use crate::TestResult;
use crate::acp_agent::prompt;
use crate::acp_session::{SESSION_POLICY, operator, scripted, start};
use crate::coverage::forward;
use crate::journal_key;
use crate::json_at::At;
use crate::mock_model::{self, Config, Fault};
use crate::origin::fixture;

/// What `larry withdraw` over `state` lists as running. The child names the
/// journal key file beside the state directory (larry#913).
fn listed_to_withdraw(state: &Path) -> TestResult<Value> {
    let mut withdraw = Command::new(env!("CARGO_BIN_EXE_larry"));
    withdraw
        .arg("withdraw")
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .env("LARRY_STATE_DIR", state)
        .stdin(Stdio::null());
    journal_key::keyed_command(&mut withdraw, &[("LARRY_STATE_DIR", state.as_os_str())])?;
    forward(&mut withdraw);
    let output = withdraw.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    Ok(json::from_slice::<Value>(&output.stdout)?
        .at("/running")?
        .clone())
}

/// A session has its own stop, so `larry withdraw` does not list it even while it runs
/// (larry#772, ADR 0221), and its next command is its own effect, which the fence still stops
/// (larry#771, ADR 0201). The model's second reply is held while the list is read, so the
/// session is live then.
#[test]
fn a_live_acp_session_is_not_listed_to_withdraw_and_its_next_effect_is_fenced() -> TestResult {
    let (state, work) = fixture()?;
    let replies = [
        r#"{"command":"touch first.txt"}"#,
        r#"{"command":"touch second.txt"}"#,
    ];
    let config = Config {
        script: vec![None, Some(Fault::Delay)],
        ..scripted(67, &replies)
    };
    mock_model::run(config, |mock| -> TestResult {
        let mut env = operator(state.path(), mock, Some(SESSION_POLICY));
        env.push(("LARRY_FENCE_CONTROL", OsString::from("revoke-after:1")));
        let mut acp = start(&env)?;
        let session = acp.open(work.path())?;
        acp.send(&prompt(2, &session, "make files"))?;
        let started = acp.recv()?;
        assert_eq!(*started.at("/params/update/sessionUpdate")?, "tool_call");
        let ended = acp.recv()?;
        assert_eq!(
            *ended.at("/params/update/sessionUpdate")?,
            "tool_call_update"
        );
        assert_eq!(listed_to_withdraw(state.path())?, json!([]));
        mock.release_delayed();
        let (_, reply) = acp.until(&json!(2))?;
        assert_eq!(*reply.at("/result/stopReason")?, "refusal", "{reply}");
        let report = reply.at("/result/_meta/larry/report")?;
        assert_eq!(*report.at("/session/commands")?, 1, "{report}");
        assert!(
            report
                .at("/denied/0")?
                .as_str()
                .is_some_and(|denied| denied.contains("revoked by name")),
            "{report}"
        );
        Ok(())
    })
}

/// The client allows every step, yet the withdrawal named for the effect after the first
/// command stops it: a second command never spawns, and the apply of the change never writes
/// the folder. Either way the turn ends a refusal naming the withdrawal, and the sealed report
/// holds the one command that ran.
#[test]
fn a_withdrawal_after_the_first_command_stops_the_next_effect_of_an_acp_session() -> TestResult {
    let first = r#"{"command":"touch first.txt"}"#;
    let done = r#"{"done":"made them"}"#;
    let cases: [(&[&str], &str); 2] = [
        (&[first, r#"{"command":"touch second.txt"}"#, done], "none"),
        (&[first, done], "failed"),
    ];
    for (replies, handoff) in cases {
        let (state, work) = fixture()?;
        mock_model::run(scripted(61, replies), |mock| -> TestResult {
            let mut env = operator(state.path(), mock, Some(SESSION_POLICY));
            env.push(("LARRY_FENCE_CONTROL", OsString::from("revoke-after:1")));
            let mut acp = start(&env)?;
            let session = acp.open(work.path())?;
            let (notes, reply) = acp.call(&prompt(2, &session, "make files"))?;
            assert_eq!(*reply.at("/result/stopReason")?, "refusal", "{reply}");
            assert!(
                notes
                    .iter()
                    .any(|note| note.to_string().contains("revoked by name")),
                "the person is told of the withdrawal: {notes:?}"
            );
            let report = reply.at("/result/_meta/larry/report")?;
            assert_eq!(*report.at("/session/commands")?, 1, "{report}");
            assert!(
                report
                    .at("/denied/0")?
                    .as_str()
                    .is_some_and(|denied| denied.contains("revoked by name")),
                "{report}"
            );
            assert_eq!(*report.at("/session/handoff")?, handoff, "{report}");
            assert_eq!(mock.served(), 2, "no model call after the refusal");
            assert!(!work.path().join("first.txt").exists(), "nothing applied");
            assert!(!work.path().join("second.txt").exists(), "nothing applied");
            Ok(())
        })?;
    }
    Ok(())
}
