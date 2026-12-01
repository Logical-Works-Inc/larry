//! The streamed session journey (larry#508), split from `acp_harbor_journey.rs` so each file
//! keeps its own job.
//!
//! Source: the OpenAI chat-completions streaming events; the Agent Client Protocol v1
//! `agent_thought_chunk` update. Requirement proved: the shipped `larry acp` asks the gateway
//! to stream, hands the client each piece of the model's reply as it lands, and only then runs
//! the step that reply names.

use super::{At, SESSION_POLICY, TempDir, TestResult, agent, fixture, json, mock_model, prompt};
use super::{Value, scripted};

#[test]
fn a_streamed_reply_is_heard_by_the_client_before_its_command_runs() -> TestResult {
    let (state, _) = fixture()?;
    let work = TempDir::new()?;
    let replies = [
        r#"{"command":"printf 'heard\n' > heard.txt"}"#,
        r#"{"done":"wrote heard.txt"}"#,
    ];
    mock_model::run(scripted(29, &replies), |mock| -> TestResult {
        let mut acp = agent(state.path(), mock, Some(SESSION_POLICY))?;
        let session = acp.open(work.path())?;
        acp.send(&prompt(2, &session, "write heard.txt"))?;
        let first = acp.recv()?;
        assert_eq!(
            *first.at("/params/update/sessionUpdate")?,
            "tool_call",
            "the first step"
        );
        assert_eq!(
            acp.drafts.concat(),
            replies.first().copied().ok_or("a first reply")?,
            "the whole first reply was heard before its command ran"
        );
        let (_, reply) = acp.until(&json!(2))?;
        assert_eq!(*reply.at("/result/stopReason")?, "end_turn", "{reply}");
        assert_eq!(acp.drafts.concat(), replies.concat(), "every reply heard");
        for body in mock.requests() {
            let request: Value = lgwks_std::json::from_slice(&body)?;
            assert_eq!(*request.at("/stream")?, true, "every request streams");
            let key = request.at("/prompt_cache_key")?.as_str();
            assert_eq!(key.map(str::len), Some(32), "one cache key: {request}");
        }
        Ok(())
    })
}
