//! The session journey a model drives with native tool calls (larry#712, ADR
//! 0185), split from `acp_harbor_journey.rs` so each file keeps its own job.
//!
//! Source: the OpenAI chat completions `tools` and `tool_calls` members.
//! Requirement proved: the shipped `larry acp` offers its tools on an
//! openai-chat route, runs each call through the same approval and executor as
//! a JSON reply, several calls of one reply in order (larry#715), answers each
//! call by its id, runs nothing for a call it cannot read, and seals a report
//! that names the protocol.

use super::{
    At, TempDir, TestResult, Value, Write, acp_session, fs, harbor_runs, json, message_text,
    mock_model, prompt, said, scripted,
};

/// The same session through the headless `larry run` door (larry#882); the name holds
/// `run_cli` and `embed`, so the mutation gate's near scope of each reaches these journeys.
#[path = "../acp_harbor_journey/headless_run.rs"]
mod run_cli_embed;

/// The 20,480 bytes of the file a session writes in one patch (larry#716): 640
/// lines of 32 bytes each, quoted so the wire has to escape them.
fn large_file() -> String {
    (0..640_u32)
        .map(|line| format!("\"{line:029}\"\n"))
        .collect()
}

/// The `apply_patch` arguments that add `big.txt` holding `file`.
fn large_patch(file: &str) -> Value {
    let added: String = file.lines().map(|line| format!("+{line}\n")).collect();
    let text = format!("*** Begin Patch\n*** Add File: big.txt\n{added}*** End Patch\n");
    json!({"text": text, "expect_digests": {}})
}

/// Source: the OpenAI `tool_calls` member holding several calls. Requirement
/// proved (larry#715, larry#716): a 20 KiB `apply_patch` sent beside another
/// call in one reply runs in its turn under its own bound and is kept whole in
/// the next request, as it is when sent alone.
#[test]
fn a_large_patch_beside_another_call_is_taken_and_kept_whole() -> TestResult {
    let file = large_file();
    let arguments = large_patch(&file).to_string();
    let batch = format!(
        "call:shell {{\"command\":\"printf x > beside.txt\"}}\ncall:apply_patch {arguments}"
    );
    let done = "call:done {\"summary\":\"wrote big.txt\"}";
    let state = TempDir::new()?;
    let work = TempDir::new()?;
    mock_model::run(scripted(3, &[&batch, done]), |mock| -> TestResult {
        let mut acp = acp_session::on(state.path(), mock, "openai-chat")?;
        let session = acp.open(work.path())?;
        let (_, reply) = acp.call(&prompt(2, &session, "Write big.txt."))?;
        assert_eq!(*reply.at("/result/stopReason")?, "end_turn", "{reply}");
        let requests = mock.requests();
        let asked = json::from_slice::<Value>(requests.get(1).ok_or("a second request")?)?;
        let kept = asked.at("/messages/2/tool_calls/1/function/arguments")?;
        assert_eq!(kept.as_str(), Some(arguments.as_str()), "the call whole");
        assert_eq!(
            fs::read_to_string(work.path().join("big.txt"))?,
            file,
            "the folder holds the whole file"
        );
        assert_eq!(
            fs::read_to_string(work.path().join("beside.txt"))?,
            "x",
            "the call beside it ran too"
        );
        assert_eq!(acp.finish()?, Some(0), "end of input is a clean exit");
        Ok(())
    })
}

/// Source: the Codex `apply_patch` shape. Requirement proved (larry#716): the
/// shipped `larry acp` writes a 20 KiB file from one patch, said as a tool call
/// or as the JSON object, keeps that reply whole in the next request, and seals
/// a record that holds the file's digests and never its text.
#[test]
fn a_session_writes_a_twenty_kibibyte_file_through_apply_patch() -> TestResult {
    let file = large_file();
    assert_eq!(file.len(), 20_480, "the file of the proof");
    let patch = large_patch(&file);
    let arguments = patch.to_string();
    let call = format!("call:apply_patch {arguments}");
    let object = json!({ "patch": patch }).to_string();
    let done_call = "call:done {\"summary\":\"wrote big.txt\"}";
    let done_object = "{\"done\":\"wrote big.txt\"}";
    for (seed, said_as, done) in [(1, &call, done_call), (2, &object, done_object)] {
        let state = TempDir::new()?;
        let work = TempDir::new()?;
        mock_model::run(scripted(seed, &[said_as, done]), |mock| -> TestResult {
            let mut acp = acp_session::on(state.path(), mock, "openai-chat")?;
            let session = acp.open(work.path())?;
            let (_, reply) = acp.call(&prompt(2, &session, "Write big.txt."))?;
            assert_eq!(*reply.at("/result/stopReason")?, "end_turn", "{reply}");
            let requests = mock.requests();
            let next = requests.get(1).ok_or("a second request")?;
            assert!(
                !std::str::from_utf8(next)?.contains("the reply is over"),
                "the patch reply is taken, not refused for its length"
            );
            assert_eq!(
                fs::read_to_string(work.path().join("big.txt"))?,
                file,
                "the folder holds the whole file"
            );
            if *said_as == call {
                let asked = json::from_slice::<Value>(next)?;
                let kept = asked.at("/messages/2/tool_calls/0/function/arguments")?;
                assert_eq!(kept.as_str(), Some(arguments.as_str()), "the call whole");
            } else {
                assert_eq!(message_text(next, 2)?, object, "the object whole");
            }
            let report = reply.at("/result/_meta/larry/report")?;
            let record = report.at("/changes/0")?;
            assert_eq!(*record.at("/kind")?, "patch", "{record}");
            assert_eq!(*record.at("/files/0/path")?, "big.txt", "{record}");
            assert!(record.to_string().len() < 256, "digests only: {record}");
            let diff = report.at("/diff")?.as_str().ok_or("the diff")?;
            let last = format!("+\"{:029}\"", 639);
            assert!(diff.contains(&last), "the report seals the whole change");
            writeln!(
                std::io::stdout().lock(),
                "20 KiB patch: reply {} bytes, next request {} bytes, report {} bytes",
                said_as.len(),
                next.len(),
                report.to_string().len()
            )?;
            assert_eq!(acp.finish()?, Some(0), "end of input is a clean exit");
            Ok(())
        })?;
    }
    Ok(())
}

/// A call of an unknown tool, then the command and the read in one reply, then
/// the summary.
const REPLIES: [&str; 3] = [
    "call:rm {\"path\":\"/\"}",
    "call:shell {\"command\":\"printf 'hello\\n' > hello.txt\"}\ncall:read {\"path\":\"hello.txt\"}",
    "call:done {\"summary\":\"wrote hello.txt\"}",
];

/// Every tool a session offers, in order (larry#272 added `read_output`, larry#948
/// `grep` and `glob`, larry#559 `finish`).
const TOOLS: [&str; 9] = [
    "shell",
    "read",
    "grep",
    "glob",
    "read_output",
    "edit",
    "apply_patch",
    "finish",
    "done",
];

/// What the model is told after it calls a tool no session offers.
const UNKNOWN_TOOL: &str = "Your reply was refused: the tool is not shell, read, grep, glob, \
                            read_output, edit, apply_patch, done or finish. Call a tool.";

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
        assert_eq!(names, TOOLS);
        assert!(first.get("tool_choice").is_none(), "several are allowed");
        let last = json::from_slice::<Value>(requests.get(2).ok_or("a last request")?)?;
        assert_eq!(*last.at("/messages/2/content")?, UNKNOWN_TOOL);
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
        assert_eq!(names, TOOLS);
        assert!(
            offered.get("parallel_tool_calls").is_none(),
            "several are allowed"
        );
        assert_eq!(
            message_text(requests.get(1).ok_or("a second request")?, 3)?,
            UNKNOWN_TOOL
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
