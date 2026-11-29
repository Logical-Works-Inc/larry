//! Journeys through the shipped `larry acp`: each step and the apply of a session's change are
//! each their own effect (larry#771, ADR 0201), so a withdrawal named for one stops it and
//! everything after it. Source: OWASP ASVS 4.0.3 section 4.2.1 (access control enforced at the
//! action's boundary) and CWE-367 (a check made once is stale at the later use).

use std::ffi::OsString;

use crate::TestResult;
use crate::acp_agent::prompt;
use crate::acp_session::{SESSION_POLICY, operator, scripted, start};
use crate::json_at::At;
use crate::mock_model;
use crate::origin::fixture;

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
