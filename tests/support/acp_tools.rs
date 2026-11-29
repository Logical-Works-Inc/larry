//! The session journey a model drives with native tool calls (larry#712, ADR
//! 0185), split from `acp_harbor_journey.rs` so each file keeps its own job.
//!
//! Source: the OpenAI chat completions `tools` and `tool_calls` members.
//! Requirement proved: the shipped `larry acp` offers its tools on an
//! openai-chat route, runs each call through the same approval and executor as
//! a JSON reply, several calls of one reply in order (larry#715), answers each
//! call by its id, runs nothing for a call it cannot read, and seals a report
//! that names the protocol.

use super::{At, TestResult, Value, Write, harbor_runs, json, message_text, said};

/// A call of an unknown tool, then the command and the read in one reply, then
/// the summary.
const REPLIES: [&str; 3] = [
    "call:rm {\"path\":\"/\"}",
    "call:shell {\"command\":\"printf 'hello\\n' > hello.txt\"}\ncall:read {\"path\":\"hello.txt\"}",
    "call:done {\"summary\":\"wrote hello.txt\"}",
];

/// The same journey on an Anthropic Messages route (larry#713): the tools go
/// with `input_schema`, a `tool_use` block runs, its `tool_result` answers it by
/// id, and the report names the protocol.
#[test]
fn a_harbor_task_driven_by_tool_use_is_rewarded_and_names_its_protocol() -> TestResult {
    harbor_runs("tool-use session", "anthropic-messages", &REPLIES, |run| {
        assert_eq!(said(run.notes), Some("wrote hello.txt"), "the done call");
        assert_eq!(run.asked, 3, "never the unknown tool");
        assert_eq!(run.mock.served(), 3, "one model call per reply");
        let requests = run.mock.requests();
        let first = json::from_slice::<Value>(requests.first().ok_or("a first request")?)?;
        let names: Vec<&str> = first
            .at("/tools")?
            .as_array()
            .ok_or("the offered tools")?
            .iter()
            .filter(|tool| tool.get("input_schema").is_some())
            .filter_map(|tool| tool.get("name")?.as_str())
            .collect();
        assert_eq!(names, ["shell", "read", "edit", "apply_patch", "done"]);
        assert!(first.get("tool_choice").is_none(), "several are allowed");
        let last = json::from_slice::<Value>(requests.get(2).ok_or("a last request")?)?;
        assert_eq!(
            *last.at("/messages/2/content")?,
            "Your reply was refused: the tool is not shell, read, edit, apply_patch or done. \
             Call a tool."
        );
        for (at, name) in ["shell", "read"].into_iter().enumerate() {
            let used = last.at(&format!("/messages/3/content/{at}"))?;
            assert_eq!(*used.at("/name")?, name, "{last}");
            let result = last.at(&format!("/messages/4/content/{at}"))?;
            assert_eq!(*result.at("/type")?, "tool_result", "{last}");
            assert_eq!(
                result.at("/tool_use_id")?,
                used.at("/id")?,
                "each result answers its use"
            );
        }
        assert_eq!(*run.report.at("/session/protocol")?, "tools");
        assert_eq!(*run.report.at("/session/commands")?, 1, "{}", run.report);
        assert_eq!(*run.report.at("/results/0/exit_code")?, 0);
        Ok(())
    })
}

#[test]
fn a_harbor_task_driven_by_tool_calls_is_rewarded_and_names_its_protocol() -> TestResult {
    harbor_runs("tool-call session", "openai-chat", &REPLIES, |run| {
        assert_eq!(said(run.notes), Some("wrote hello.txt"), "the done call");
        assert_eq!(
            run.asked, 3,
            "the command, the read, then the change; never the unknown tool"
        );
        assert_eq!(run.mock.served(), 3, "one model call per reply");
        let requests = run.mock.requests();
        let first = requests.first().ok_or("a first request")?;
        let offered = json::from_slice::<Value>(first)?;
        let tools = offered.at("/tools")?;
        let names: Vec<&str> = tools
            .as_array()
            .ok_or("the offered tools")?
            .iter()
            .filter_map(|tool| tool.get("function")?.get("name")?.as_str())
            .collect();
        assert_eq!(names, ["shell", "read", "edit", "apply_patch", "done"]);
        assert!(
            offered.get("parallel_tool_calls").is_none(),
            "several are allowed"
        );
        assert_eq!(
            message_text(requests.get(1).ok_or("a second request")?, 3)?,
            "Your reply was refused: the tool is not shell, read, edit, apply_patch or done. \
             Call a tool."
        );
        let last = json::from_slice::<Value>(requests.get(2).ok_or("a last request")?)?;
        for (at, answered, name) in [(0, 5, "shell"), (1, 6, "read")] {
            let called = last.at(&format!("/messages/4/tool_calls/{at}"))?;
            assert_eq!(*called.at("/function/name")?, name, "{last}");
            assert_eq!(*last.at(&format!("/messages/{answered}/role"))?, "tool");
            assert_eq!(
                last.at(&format!("/messages/{answered}/tool_call_id"))?,
                called.at("/id")?,
                "each result answers its call"
            );
        }
        assert_eq!(*run.report.at("/session/protocol")?, "tools");
        assert_eq!(*run.report.at("/session/commands")?, 1, "{}", run.report);
        assert_eq!(*run.report.at("/results/0/exit_code")?, 0);
        writeln!(
            std::io::stdout().lock(),
            "first tool-call request: {} bytes, {} of them tool schemas",
            first.len(),
            tools.to_string().len()
        )?;
        Ok(())
    })
}
