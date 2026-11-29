//! The session journey a model drives with native tool calls (larry#712, ADR
//! 0185), split from `acp_harbor_journey.rs` so each file keeps its own job.
//!
//! Source: the OpenAI chat completions `tools` and `tool_calls` members.
//! Requirement proved: the shipped `larry acp` offers its tools on an
//! openai-chat route, runs each call through the same approval and executor as
//! a JSON reply, several calls of one reply in order (larry#715), answers each
//! call by its id, runs nothing for a call it cannot read, and seals a report
//! that names the protocol.

use super::{At, HarborRun, TestResult, Value, Write, harbor_runs, json, message_text, said};

/// A call of an unknown tool, then the command and the read in one reply, then
/// the summary.
const REPLIES: [&str; 3] = [
    "call:rm {\"path\":\"/\"}",
    "call:shell {\"command\":\"printf 'hello\\n' > hello.txt\"}\ncall:read {\"path\":\"hello.txt\"}",
    "call:done {\"summary\":\"wrote hello.txt\"}",
];

/// What every tool journey shows whatever its shape: the done call's summary,
/// two steps asked for and never the unknown tool, one model call per reply, and
/// a sealed report of one command in the tool protocol. The result is the first
/// request's body and the last one's.
fn spoke_tools(run: &HarborRun<'_>) -> TestResult<(Vec<u8>, Value)> {
    assert_eq!(said(run.notes), Some("wrote hello.txt"), "the done call");
    assert_eq!(run.mock.served(), 3, "one model call per reply");
    assert_eq!(*run.report.at("/session/protocol")?, "tools");
    assert_eq!(*run.report.at("/session/commands")?, 1, "{}", run.report);
    assert_eq!(*run.report.at("/results/0/exit_code")?, 0);
    let mut requests = run.mock.requests();
    let last = json::from_slice::<Value>(requests.get(2).ok_or("a last request")?)?;
    Ok((requests.swap_remove(0), last))
}

/// The names of the flat tool entries of `first` that carry `schema`, the shape
/// the Messages and Responses requests declare tools in.
fn flat_names<'v>(first: &'v Value, schema: &str) -> TestResult<Vec<&'v str>> {
    Ok(first
        .at("/tools")?
        .as_array()
        .ok_or("the offered tools")?
        .iter()
        .filter(|tool| tool.get(schema).is_some())
        .filter_map(|tool| tool.get("name")?.as_str())
        .collect())
}

/// The same journey on an Anthropic Messages route (larry#713): the tools go
/// with `input_schema`, a `tool_use` block runs, its `tool_result` answers it by
/// id, and the report names the protocol.
#[test]
fn a_harbor_task_driven_by_tool_use_is_rewarded_and_names_its_protocol() -> TestResult {
    harbor_runs("tool-use session", "anthropic-messages", &REPLIES, |run| {
        assert_eq!(run.asked, 3, "never the unknown tool");
        let (first, last) = spoke_tools(run)?;
        let first = json::from_slice::<Value>(&first)?;
        assert_eq!(
            flat_names(&first, "input_schema")?,
            ["shell", "read", "edit", "apply_patch", "done"]
        );
        assert!(first.get("tool_choice").is_none(), "several are allowed");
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
        Ok(())
    })
}

/// The same journey on an OpenAI Responses route (larry#714): flat tools go
/// with nothing stored at the gateway, the `function_call` items run, they go
/// back with their reasoning, and each is answered under its `call_id`.
#[test]
fn a_harbor_task_driven_by_function_calls_is_rewarded_and_names_its_protocol() -> TestResult {
    let kind = "openai-responses";
    harbor_runs("function-call session", kind, &REPLIES, |run| {
        assert_eq!(run.asked, 3, "never the unknown tool");
        let (first, last) = spoke_tools(run)?;
        let first = json::from_slice::<Value>(&first)?;
        assert_eq!(
            flat_names(&first, "parameters")?,
            ["shell", "read", "edit", "apply_patch", "done"]
        );
        assert_eq!(*first.at("/store")?, false);
        assert_eq!(*last.at("/input/4/type")?, "reasoning", "{last}");
        for (at, answered, name) in [(5, 7, "shell"), (6, 8, "read")] {
            let called = last.at(&format!("/input/{at}"))?;
            assert_eq!(*called.at("/name")?, name, "{last}");
            let result = last.at(&format!("/input/{answered}"))?;
            assert_eq!(*result.at("/type")?, "function_call_output", "{last}");
            assert_eq!(
                result.at("/call_id")?,
                called.at("/call_id")?,
                "each result answers its call"
            );
        }
        Ok(())
    })
}

#[test]
fn a_harbor_task_driven_by_tool_calls_is_rewarded_and_names_its_protocol() -> TestResult {
    harbor_runs("tool-call session", "openai-chat", &REPLIES, |run| {
        assert_eq!(
            run.asked, 3,
            "the command, the read, then the change; never the unknown tool"
        );
        let (first, last) = spoke_tools(run)?;
        let offered = json::from_slice::<Value>(&first)?;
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
            message_text(run.mock.requests().get(1).ok_or("a second request")?, 3)?,
            "Your reply was refused: the tool is not shell, read, edit, apply_patch or done. \
             Call a tool."
        );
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
        writeln!(
            std::io::stdout().lock(),
            "first tool-call request: {} bytes, {} of them tool schemas",
            first.len(),
            tools.to_string().len()
        )?;
        Ok(())
    })
}
