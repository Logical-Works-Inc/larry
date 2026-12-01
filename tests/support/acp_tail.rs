//! The session journey of a command that fails at its tail (larry#512), split
//! from `acp_harbor_journey.rs` so each file keeps its own job.
//!
//! Source: a compiler and a test runner print their verdict last (head(1),
//! tail(1)). Requirement proved: the shipped `larry acp` hands the model the
//! first 2 KiB and the last 6 KiB of a long stream with the count of the bytes
//! between them, and the sealed report keeps the same, below and past the bytes
//! the capture itself keeps.

use super::{
    At, SESSION_POLICY, TempDir, TestResult, agent, fixture, json, message_text, mock_model,
    prompt, scripted, verify,
};

/// The line a failing command prints last.
const ERROR: &str = "error: the build failed at its end";

/// Bytes of the start of a stream the model is shown.
const HEAD: usize = 2_048;

/// Bytes of its end.
const TAIL: usize = 6_144;

/// Filler before the error: just past what is shown, the 100 KiB of the report
/// of the defect, and twice what the capture keeps.
const FILLERS: [usize; 3] = [9_000, 102_400, 2_097_152];

#[test]
fn a_session_command_that_fails_at_its_tail_shows_the_model_the_error() -> TestResult {
    for (seed, filler) in (0_u64..).zip(FILLERS) {
        let (state, _) = fixture()?;
        let work = TempDir::new()?;
        let command =
            format!("head -c {filler} /dev/zero | tr '\\000' x; echo; echo '{ERROR}'; exit 1");
        let first = json!({ "command": command }).to_string();
        let replies = [first.as_str(), r#"{"done":"the build failed"}"#];
        let end = format!("\n{ERROR}\n");
        let total = filler.saturating_add(end.len());
        let cut = total.saturating_sub(HEAD.saturating_add(TAIL));
        let shown = format!(
            "{}\n… {cut} bytes cut …\n{}{end}",
            "x".repeat(HEAD),
            "x".repeat(TAIL.saturating_sub(end.len())),
        );
        mock_model::run(scripted(seed, &replies), |mock| -> TestResult {
            let mut acp = agent(state.path(), mock, Some(SESSION_POLICY))?;
            let session = acp.open(work.path())?;
            let (_, reply) = acp.call(&prompt(2, &session, "run the build"))?;
            assert_eq!(*reply.at("/result/stopReason")?, "end_turn", "{reply}");
            let second = mock.requests().get(1).cloned().ok_or("a second request")?;
            let said = message_text(&second, 3)?;
            let (status, streams) = said.split_once('\n').ok_or("a status line")?;
            assert_eq!(
                streams,
                format!("stdout:\n{shown}\nstderr:\n"),
                "seed {seed}: the model sees both ends and the count between them"
            );
            // The whole output is kept under its ref for `read_output` (larry#272).
            assert!(
                status.starts_with(
                    "exit status 1 (a stream over 8192 bytes was cut in the middle); the whole output, "
                ) && status.contains(" bytes, is kept as ref "),
                "seed {seed}: {status}"
            );
            let report = reply.at("/result/_meta/larry/report")?;
            assert_eq!(
                *report.at("/results/0/stdout")?,
                shown.as_str(),
                "seed {seed}: the report keeps what the model saw"
            );
            assert_eq!(
                *report.at("/results/0/stdout_dropped")?,
                u64::try_from(cut)?,
                "seed {seed}: the dropped count"
            );
            assert_eq!(
                *report.at("/results/0/stdout_bytes")?,
                u64::try_from(total)?,
                "seed {seed}: every byte of the stream is accounted"
            );
            let (code, verdict) = verify(state.path(), report)?;
            assert_eq!(code, Some(2), "seed {seed}: the seal verifies: {verdict}");
            Ok(())
        })?;
    }
    Ok(())
}
