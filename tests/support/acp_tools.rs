//! The session journey a model drives with native tool calls (larry#712, ADR
//! 0178), split from `acp_harbor_journey.rs` so each file keeps its own job.
//!
//! Source: the OpenAI chat completions `tools` and `tool_calls` members.
//! Requirement proved: the shipped `larry acp` offers its tools on an
//! openai-chat route, runs each call through the same approval and executor as
//! a JSON reply, answers each call by its id, runs nothing for a call it cannot
//! read, and seals a report that names the protocol.

use super::{At, TestResult, Value, Write, harbor_runs, json, message_text, said};

/// A call of an unknown tool, the command, the read and the summary.
const REPLIES: [&str; 4] = [
    "call:rm {\"path\":\"/\"}",
    "call:shell {\"command\":\"printf 'hello\\n' > hello.txt\"}",
    "call:read {\"path\":\"hello.txt\"}",
    "call:done {\"summary\":\"wrote hello.txt\"}",
];

#[test]
fn a_harbor_task_driven_by_tool_calls_is_rewarded_and_names_its_protocol() -> TestResult {
    harbor_runs("tool-call session", &REPLIES, |run| {
        assert_eq!(said(run.notes), Some("wrote hello.txt"), "the done call");
        assert_eq!(
            run.asked, 3,
            "the command, the read, then the change; never the unknown tool"
        );
        assert_eq!(run.mock.served(), 4, "one model call per tool call");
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
        assert_eq!(
            *offered.at("/parallel_tool_calls")?,
            false,
            "one call a reply is asked for"
        );
        assert_eq!(
            message_text(requests.get(1).ok_or("a second request")?, 3)?,
            "Your reply was refused: the tool is not shell, read, edit, apply_patch or done. \
             Call exactly one tool."
        );
        let last = json::from_slice::<Value>(requests.get(3).ok_or("a last request")?)?;
        for (asked, answered, name) in [(4, 5, "shell"), (6, 7, "read")] {
            let called = last.at(&format!("/messages/{asked}/tool_calls/0"))?;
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
