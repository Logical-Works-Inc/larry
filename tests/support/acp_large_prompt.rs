//! The session journey of a legal instruction whose session document passes the
//! 64 KiB identity-field bound (larry#481), split from `acp_harbor_journey.rs`
//! so each file keeps its own job.
//!
//! Source: JSON (RFC 8259, section 7) writes each line break of a string as two
//! bytes, so a document that holds an instruction is longer than the
//! instruction. Requirement proved: the shipped `larry acp` runs an instruction
//! within its own bound although the document bound as the effect's payload is
//! past the bound of one identity field.

use super::{
    At, Config, SESSION_POLICY, TempDir, TestResult, agent, fixture, mock_model, prompt, scripted,
    verify,
};

/// The session's own bound on one instruction, and the bound one identity field
/// of a display binding keeps.
const BOUND: usize = 65_536;

/// Lines of the instruction: each one line break the document writes twice.
const LINES: usize = 7_000;

/// The model route's bound on one request body.
const ROUTE_BYTES: usize = 1_048_576;

#[test]
fn a_session_whose_document_passes_the_field_bound_runs() -> TestResult {
    let instruction = "build it\n".repeat(LINES);
    assert!(instruction.len() <= BOUND, "the instruction is legal");
    assert!(
        instruction.len().saturating_add(LINES) > BOUND,
        "the document that holds it is past the field bound"
    );
    let (state, _) = fixture()?;
    let work = TempDir::new()?;
    let replies = [r#"{"done":"read it"}"#];
    // The request carries the instruction escaped, so the model takes bodies up
    // to the route's own bound.
    let config = Config {
        max_body_bytes: ROUTE_BYTES,
        ..scripted(481, &replies)
    };
    mock_model::run(config, |mock| -> TestResult {
        let mut acp = agent(state.path(), mock, Some(SESSION_POLICY))?;
        let session = acp.open(work.path())?;
        let (_, reply) = acp.call(&prompt(2, &session, &instruction))?;
        assert_eq!(*reply.at("/result/stopReason")?, "end_turn", "{reply}");
        assert_eq!(mock.requests().len(), 1, "the model was asked once");
        let report = reply.at("/result/_meta/larry/report")?;
        let (code, verdict) = verify(state.path(), report)?;
        assert_eq!(code, Some(2), "the seal verifies: {verdict}");
        Ok(())
    })
}
