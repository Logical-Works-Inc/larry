//! Native tool calls on an OpenAI-compatible route (larry#712, ADR 0185): a
//! session offers its steps as function tools, takes `tool_calls` back and runs
//! each through the same gate and executor path as the JSON reply, so the two
//! protocols seal one report. A call the session cannot read is refused by name
//! and runs nothing, and a gateway that refuses tools keeps the JSON protocol.
//! Source: the OpenAI Chat Completions `tools` and `tool_calls` shapes, CWE-20
//! (hostile input) and CWE-770 (every bound holds).

use std::io::Write;

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::super::super::session_turn::{SYSTEM, SYSTEM_TOOLS};
use super::super::super::sim_gateway::{Reply, Scripted, TestResult};
use super::super::{Approval, Stop};
use super::{HOST_POLICY, Ran, member, session, session_in, session_of};

/// The same sessions on an Anthropic Messages route (ADR 0196).
#[path = "sim_session_tool_use.rs"]
mod messages;

/// The same sessions on an OpenAI Responses route (larry#714).
#[path = "sim_session_responses.rs"]
mod responses;

/// The same sessions with every reply streamed (larry#508).
#[path = "sim_session_stream.rs"]
mod stream;

/// Several calls in one reply (ADR 0203).
#[path = "sim_session_batch.rs"]
mod batch;

/// A cut output read back by its ref (larry#272).
#[path = "sim_session_outputs.rs"]
mod outputs;

/// A search, a ranged read and an edit (larry#948).
#[path = "sim_session_search.rs"]
mod search;

/// The verification gate through a whole session (larry#559).
#[path = "sim_session_finish.rs"]
mod finish;

/// One step of a session, as the JSON protocol says it and as a tool call does.
struct Step {
    /// The JSON protocol's reply.
    said: String,
    /// The tool a native reply calls.
    tool: &'static str,
    /// That call's arguments.
    arguments: Value,
}

impl Step {
    /// A step whose JSON reply holds `key` and `value`, called as `tool`.
    fn new(key: &str, value: Value, tool: &'static str, arguments: Value) -> Self {
        let mut said = lgwks_std::json::Map::new();
        said.insert(key.to_owned(), value);
        Self {
            said: Value::Object(said).to_string(),
            tool,
            arguments,
        }
    }
}

/// A 200 chat completion carrying `calls` as `tool_calls`, each a tool name and
/// the text of its arguments.
fn completion(calls: &[(&str, String)], finish: &str) -> Reply {
    let calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(at, call)| {
            json!({"id": format!("call_{at}"), "type": "function",
                   "function": {"name": call.0, "arguments": call.1}})
        })
        .collect();
    Reply::Document(
        json!({"choices": [{
            "message": {"role": "assistant", "content": null, "tool_calls": calls},
            "finish_reason": finish,
        }]})
        .to_string(),
    )
}

/// One native call of `tool` with `arguments`.
fn call(tool: &str, arguments: &Value) -> Reply {
    completion(&[(tool, arguments.to_string())], "tool_calls")
}

/// The steps one seed takes over a `notes.txt` holding `before`: a read, a
/// command, an edit, a patch and done, with seeded texts.
fn steps(seed: u64, before: &str) -> TestResult<Vec<Step>> {
    let mut rng = Seeded::from_seed(seed);
    let word = format!("w{}", rng.below(1_000_000)?);
    let added = format!("a{}", rng.below(1_000_000)?);
    let digest = |text: &str| lgwks_std::hash::blake3(text.as_bytes()).to_hex();
    let edited = before.replace("alpha", &word);
    let read = json!({"path": "notes.txt"});
    let command = json!({"command": "cat notes.txt"});
    let edit = json!({"path": "notes.txt", "old": "alpha", "new": word,
                      "expect_digest": digest(before)});
    let patch = json!({
        "text": format!("*** Begin Patch\n*** Update File: notes.txt\n@@\n-{word}\n+{added}\n*** Add File: more.txt\n+{added}\n*** End Patch\n"),
        "expect_digests": {"notes.txt": digest(&edited)},
    });
    let summary = format!("changed {added}");
    Ok(vec![
        Step::new("read", json!("notes.txt"), "read", read),
        Step::new("command", json!("cat notes.txt"), "shell", command),
        Step::new("edit", edit.clone(), "edit", edit),
        Step::new("patch", patch.clone(), "apply_patch", patch),
        Step::new("done", json!(summary), "done", json!({"summary": summary})),
    ])
}

/// The member `name` of the request at `at`.
fn asked<'r>(ran: &'r Ran, at: usize, name: &str) -> Option<&'r Value> {
    ran.requests.get(at)?.get(name)
}

/// `value` as the model reads it, the prompt-cache hints aside (larry#508, ADR 0239): no
/// `cache_control` member, and a text the hints made one marked block its string again.
/// The streamed sims assert the hints themselves.
fn unmarked(value: &Value) -> Value {
    match *value {
        Value::Array(ref items) => {
            if let (1, Some(block)) = (items.len(), items.first().and_then(Value::as_object))
                && block.get("type").and_then(Value::as_str) == Some("text")
                && block.contains_key("cache_control")
                && let Some(text) = block.get("text")
            {
                return text.clone();
            }
            Value::Array(items.iter().map(unmarked).collect())
        }
        Value::Object(ref members) => Value::Object(
            members
                .iter()
                .filter(|&(name, _)| name != "cache_control")
                .map(|(name, item)| (name.to_owned(), unmarked(item)))
                .collect(),
        ),
        ref other @ (Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | _) => {
            other.clone()
        }
    }
}

/// The tools the first request of `native` offers, and the tools the first
/// request of `chat` offers, each chat `function` rewritten by `shape` into the
/// native kind's form: a native kind offers exactly the chat tools.
fn offered_as(
    native: &Ran,
    chat: &Ran,
    shape: impl Fn(&Value) -> Value,
) -> TestResult<(Vec<Value>, Vec<Value>)> {
    let offered = asked(native, 0, "tools")
        .and_then(Value::as_array)
        .ok_or("the request offers tools")?;
    let chat_offered = asked(chat, 0, "tools")
        .and_then(Value::as_array)
        .ok_or("the chat request offers tools")?;
    let want = chat_offered
        .iter()
        .filter_map(|tool| tool.get("function"))
        .map(shape)
        .collect();
    Ok((offered.iter().map(unmarked).collect(), want))
}

/// One seeded session on a route of `kind` over a `notes.txt` holding `before`,
/// the person approving every step: the run each protocol's twin test compares.
fn seeded(kind: &str, label: &str, replies: Vec<Reply>, before: &str) -> TestResult<Ran> {
    session_of(
        kind,
        label,
        replies,
        Scripted::new(vec![Approval::Run; 4]),
        HOST_POLICY,
        |work| Ok(std::fs::write(work.join("notes.txt"), before)?),
    )
}

/// What of a sealed report both protocols must agree on: everything but the
/// task's own identity, the route (each run has its own gateway), the name of
/// the protocol and each command's process group and duration.
fn sealed(ran: &Ran) -> TestResult<Value> {
    let mut session = member(ran, "/session")?.clone();
    let object = session.as_object_mut().ok_or("the session is an object")?;
    object.remove("route");
    object.remove("protocol");
    let mut results = member(ran, "/results")?.clone();
    for result in results.as_array_mut().ok_or("the results are a list")? {
        let object = result.as_object_mut().ok_or("a result is an object")?;
        object.remove("pgid");
        object.remove("duration_ms");
    }
    Ok(json!({
        "session": session,
        "results": results,
        "changes": member(ran, "/changes")?,
        "authored": member(ran, "/authored")?,
        "denied": member(ran, "/denied")?,
        "accepted": ran.ended.report.accepted(),
    }))
}

/// A seeded session driven once by JSON replies and once by native tool calls
/// seals the same report, shows the person the same steps and the model the same
/// observations, and the native run names its protocol and speaks it: tools on
/// the request, then the call and its result in the history.
#[test]
fn sim_native_tool_calls_seal_the_same_receipt_as_the_json_path() -> TestResult {
    for seed in 0..8_u64 {
        let before = format!("alpha\nseed {seed}\n");
        let run = |native: bool| -> TestResult<Ran> {
            let replies = steps(seed, &before)?
                .iter()
                .map(|step| {
                    if native {
                        call(step.tool, &step.arguments)
                    } else {
                        Reply::from(step.said.clone())
                    }
                })
                .collect();
            session_in(
                "sim-native-same",
                replies,
                Scripted::new(vec![Approval::Run; 4]),
                HOST_POLICY,
                |work| Ok(std::fs::write(work.join("notes.txt"), &before)?),
            )
        };
        let (native, text) = (run(true)?, run(false)?);
        assert_eq!(sealed(&native)?, sealed(&text)?, "seed {seed}: one report");
        assert_eq!(
            native.observer.started, text.observer.started,
            "seed {seed}"
        );
        assert_eq!(
            native.observer.observations, text.observer.observations,
            "seed {seed}: the model is shown the same results"
        );
        assert_eq!(native.observer.messages, text.observer.messages);
        assert_eq!(member(&native, "/session/stop")?, &json!("end_turn"));
        assert_eq!(member(&native, "/session/commands")?, &json!(1));
        assert_eq!(member(&native, "/session/edits")?, &json!(2));
        assert_eq!(member(&native, "/session/reads")?, &json!(1));
        assert_eq!(member(&native, "/session/protocol")?, &json!("tools"));

        let first = native.requests.first().ok_or("a first request")?;
        let offered: Vec<&str> = first
            .get("tools")
            .and_then(Value::as_array)
            .ok_or("the request offers tools")?
            .iter()
            .filter_map(|tool| tool.get("function")?.get("name")?.as_str())
            .collect();
        assert_eq!(
            offered,
            [
                "shell",
                "read",
                "grep",
                "glob",
                "read_output",
                "edit",
                "apply_patch",
                "finish",
                "done"
            ]
        );
        let second = native.requests.get(1).ok_or("a second request")?;
        let turns = second
            .get("messages")
            .and_then(Value::as_array)
            .ok_or("the request holds messages")?;
        assert_eq!(turns.len(), 4, "system, task, the call, its result");
        assert_eq!(
            turns.get(2),
            Some(
                &json!({"role": "assistant", "content": null, "tool_calls": [{
                    "id": "call_0", "type": "function",
                    "function": {"name": "read", "arguments": "{\"path\":\"notes.txt\"}"},
                }]})
            ),
            "seed {seed}: the model's own call"
        );
        assert_eq!(
            turns.get(3),
            Some(&json!({"role": "tool", "tool_call_id": "call_0",
                         "content": native.observer.observations.first()})),
            "seed {seed}: answered under its id"
        );
    }
    Ok(())
}

/// A 200 whose single choice holds `message` and finished with `finish`.
fn choice(message: &Value, finish: &str) -> Reply {
    Reply::Document(json!({"choices": [{"message": message, "finish_reason": finish}]}).to_string())
}

/// The messages of the request at `at`.
fn turns(ran: &Ran, at: usize) -> TestResult<&Vec<Value>> {
    Ok(ran
        .requests
        .get(at)
        .and_then(|request| request.get("messages"))
        .and_then(Value::as_array)
        .ok_or("the request holds messages")?)
}

/// The text of turn `index` of the request at `at`.
fn turn_text(ran: &Ran, at: usize, index: usize) -> TestResult<&str> {
    Ok(turns(ran, at)?
        .get(index)
        .and_then(|turn| turn.get("content"))
        .and_then(Value::as_str)
        .ok_or("the turn is text")?)
}

/// A call the session cannot read is refused by its exact reason, runs nothing,
/// asks the person nothing and never enters the history as a call with no
/// result; the model is asked again (CWE-20).
#[test]
fn sim_a_malformed_tool_call_is_refused_and_runs_nothing() -> TestResult {
    let raw = |calls: Value, finish: &str| choice(&json!({"tool_calls": calls}), finish);
    let one =
        |id: &str, function: Value| raw(json!([{"id": id, "function": function}]), "tool_calls");
    let shell = |arguments: &str| completion(&[("shell", arguments.to_owned())], "tool_calls");
    let long_id = "i".repeat(129);
    let long = format!("{{\"command\":\"{}\"}}", "x".repeat(8192));
    let run = json!({"name": "shell", "arguments": "{\"command\":\"true\"}"});
    let torn = "the call lacks an id, a name or its arguments text";
    let shape = "the arguments must be an object holding exactly the tool's member";
    let cases: Vec<(Reply, &str)> = vec![
        (raw(json!("x"), "tool_calls"), torn),
        (raw(json!([]), "tool_calls"), torn),
        (raw(Value::Null, "tool_calls"), torn),
        (one("", run.clone()), torn),
        (one(&long_id, run.clone()), torn),
        (raw(json!([{"function": run}]), "tool_calls"), torn),
        (one("c", json!({"arguments": "{}"})), torn),
        (
            one(
                "c",
                json!({"name": "shell", "arguments": {"command": "true"}}),
            ),
            torn,
        ),
        (
            completion(&[("rm", String::from("{}"))], "tool_calls"),
            "the tool is not shell, read, grep, glob, read_output, edit, apply_patch, done or finish",
        ),
        (
            completion(
                &vec![("shell", String::from("{\"command\":\"true\"}")); 17],
                "tool_calls",
            ),
            "the reply made more than 16 calls; none ran",
        ),
        (shell("{"), "the reply is not JSON ("),
        (shell("[1]"), shape),
        (shell("{\"command\":\"true\",\"more\":1}"), shape),
        (shell("{\"cmd\":\"true\"}"), shape),
        (shell("{\"command\":7}"), "the value must be a string"),
        (shell("{\"command\":\" \"}"), "the command is empty"),
        (
            shell("{\"command\":\"a\\u0000\"}"),
            "the command, path, edit or patch text holds a NUL byte",
        ),
        (shell(&long), "the reply is over 8192 bytes"),
        (
            completion(&[("edit", String::from("{\"path\":\"a\"}"))], "tool_calls"),
            "the edit must hold exactly path, old, new and expect_digest",
        ),
        (
            completion(&[("apply_patch", String::from("[]"))], "tool_calls"),
            "the patch must hold exactly text and the expect_digests object",
        ),
    ];
    for (bad, fault) in cases {
        let done = call("done", &json!({"summary": "gave up"}));
        let ran = session(
            "sim-native-torn",
            vec![bad, done],
            Scripted::new(vec![Approval::Run]),
            HOST_POLICY,
        )?;
        assert!(
            matches!(ran.ended.stop, Stop::EndTurn),
            "{fault}: {:?}",
            ran.ended.stop
        );
        assert!(ran.observer.started.is_empty(), "{fault}: nothing started");
        assert_eq!(member(&ran, "/results")?, &json!([]), "{fault}");
        assert_eq!(member(&ran, "/changes")?, &json!([]), "{fault}");
        let told = turn_text(&ran, 1, 3)?;
        assert!(
            told.starts_with(&format!("Your reply was refused: {fault}"))
                && told.ends_with(". Call a tool."),
            "{fault}: {told}"
        );
        assert!(
            turns(&ran, 1)?
                .iter()
                .all(|turn| turn.get("tool_calls").is_none()),
            "{fault}: no call is echoed without a result"
        );
    }
    Ok(())
}

/// A call cut by the token limit ends the session as the model's refusal, three
/// refused calls in a row end it too, and nothing runs either way.
#[test]
fn sim_a_cut_or_repeated_bad_call_ends_the_session() -> TestResult {
    let cut = completion(&[("shell", String::from("{\"command\":\"tr"))], "length");
    let ran = session(
        "sim-native-cut",
        vec![cut],
        Scripted::new(Vec::new()),
        HOST_POLICY,
    )?;
    assert_eq!(
        ran.ended.stop,
        Stop::Refusal(String::from(
            "model: the model did not finish its reply (finish_reason length)"
        ))
    );
    assert_eq!(member(&ran, "/results")?, &json!([]));

    let bad = completion(&[("rm", String::from("{}"))], "tool_calls");
    let ran = session(
        "sim-native-three",
        vec![bad; 4],
        Scripted::new(Vec::new()),
        HOST_POLICY,
    )?;
    assert_eq!(ran.requests.len(), 3);
    assert!(matches!(ran.ended.stop, Stop::Refusal(_)));
    assert_eq!(turn_text(&ran, 1, 2)?, "(called rm with {})");
    assert_eq!(member(&ran, "/results")?, &json!([]));
    Ok(())
}

/// The bounds a call is held to are exact: an id of 128 bytes runs, arguments
/// of exactly 8192 bytes reach the patch, and a gateway that says `stop` beside
/// its calls is still heard.
#[test]
fn sim_a_call_at_every_bound_still_runs() -> TestResult {
    let id = "i".repeat(128);
    let run = choice(
        &json!({"tool_calls": [{"id": id, "function":
            {"name": "shell", "arguments": "{\"command\":\"true\"}"}}]}),
        "stop",
    );
    let patch = |text: &str| json!({"text": text, "expect_digests": {}}).to_string();
    let padding = 8192_usize.saturating_sub(patch("").len());
    let exact = patch(&"x".repeat(padding));
    assert_eq!(exact.len(), 8192);
    let ran = session(
        "sim-native-bounds",
        vec![
            run,
            completion(&[("apply_patch", exact)], "tool_calls"),
            call("done", &json!({"summary": "ok"})),
        ],
        Scripted::new(vec![Approval::Run; 2]),
        HOST_POLICY,
    )?;
    assert!(
        matches!(ran.ended.stop, Stop::EndTurn),
        "{:?}",
        ran.ended.stop
    );
    assert_eq!(member(&ran, "/session/commands")?, &json!(1));
    assert_eq!(member(&ran, "/session/edits")?, &json!(1));
    assert_eq!(
        turns(&ran, 1)?
            .get(3)
            .and_then(|turn| turn.get("tool_call_id")),
        Some(&json!(id))
    );
    Ok(())
}

/// The bytes of the request at `at`, as JSON.
fn asked_bytes(ran: &Ran, at: usize) -> TestResult<usize> {
    Ok(ran.requests.get(at).ok_or("the request")?.to_string().len())
}

/// A gateway that refuses a request for its tools is asked again in the JSON
/// protocol, once, with no tools, and the report names that protocol; a bad
/// reply is then asked for a JSON object.
#[test]
fn sim_a_gateway_that_refuses_tools_keeps_the_json_protocol() -> TestResult {
    for status in [400_u16, 404, 422] {
        let refused = Reply::Refused {
            status,
            body: String::from("{\"error\":{\"message\":\"model does not support TOOLS\"}}"),
        };
        let ran = session(
            "sim-native-refused",
            vec![
                refused,
                Reply::from("run it"),
                Reply::from("{\"command\":\"true\"}"),
                Reply::from("{\"done\":\"ok\"}"),
            ],
            Scripted::new(vec![Approval::Run]),
            HOST_POLICY,
        )?;
        assert!(
            matches!(ran.ended.stop, Stop::EndTurn),
            "{status}: {:?}",
            ran.ended.stop
        );
        assert_eq!(
            member(&ran, "/session/protocol")?,
            &json!("json"),
            "{status}"
        );
        assert_eq!(member(&ran, "/session/commands")?, &json!(1), "{status}");
        let asked = |at: usize| {
            ran.requests
                .get(at)
                .and_then(|request| request.get("tools"))
        };
        assert!(asked(0).is_some(), "{status}: tools are offered first");
        assert!(asked(1).is_none(), "{status}: then none");
        assert_eq!(turn_text(&ran, 0, 0)?, SYSTEM_TOOLS);
        assert_eq!(turn_text(&ran, 1, 0)?, SYSTEM);
        writeln!(
            std::io::stdout().lock(),
            "first request: {} bytes offering tools, {} in the JSON protocol",
            asked_bytes(&ran, 0)?,
            asked_bytes(&ran, 1)?
        )?;
        assert!(
            turn_text(&ran, 2, 3)?.contains("Reply with exactly one JSON object"),
            "{status}: the JSON protocol asks for JSON"
        );
    }
    Ok(())
}

/// Only a tools refusal turns to the JSON protocol, and only before a call was
/// made: every other refusal, a second one and a late one end the session.
#[test]
fn sim_any_other_refusal_ends_a_native_session() -> TestResult {
    let refused = |status: u16, message: &str| Reply::Refused {
        status,
        body: json!({"error": {"message": message}}).to_string(),
    };
    let late = vec![
        call("shell", &json!({"command": "true"})),
        refused(400, "bad tool_call_id"),
    ];
    let cases: [(Vec<Reply>, usize, &str); 4] = [
        (vec![refused(400, "bad temperature")], 1, "tools"),
        (vec![refused(500, "tool server down")], 1, "tools"),
        (
            vec![refused(400, "no tools"), refused(400, "no tools")],
            2,
            "json",
        ),
        (late, 2, "tools"),
    ];
    for (replies, served, protocol) in cases {
        let ran = session(
            "sim-native-other",
            replies,
            Scripted::new(vec![Approval::Run]),
            HOST_POLICY,
        )?;
        assert_eq!(ran.requests.len(), served, "{protocol}");
        assert!(
            matches!(ran.ended.stop, Stop::Refusal(_)),
            "{:?}",
            ran.ended.stop
        );
        assert_eq!(member(&ran, "/session/protocol")?, &json!(protocol));
    }
    Ok(())
}

/// A streamed reply's call is gathered from its chunks and runs; more calls
/// than the bound are refused, and a part with no index belongs to no call.
#[test]
fn sim_a_streamed_tool_call_is_gathered_and_bounded() -> TestResult {
    let chunk = |delta: Value, finish: Value| {
        format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": delta, "finish_reason": finish}]})
        )
    };
    let part = |part: Value| chunk(json!({"tool_calls": [part]}), Value::Null);
    let end = format!("{}data: [DONE]\n\n", chunk(json!({}), json!("tool_calls")));
    let named = json!({"index": 0, "id": "s1", "function": {"name": "shell", "arguments": ""}});
    let piece = |text: &str| {
        part(json!({"index": 0, "id": "s1", "function": {"name": "shell", "arguments": text}}))
    };
    let streamed = [
        part(named),
        piece("{\"command\":"),
        part(json!({"function": {"arguments": "lost"}})),
        piece("\"true\"}"),
        end.clone(),
    ]
    .concat();
    let many: String = (0..20_u64)
        .map(|index| part(json!({"index": index, "id": "m", "function": {"name": "shell"}})))
        .chain([end])
        .collect();
    let ran = session(
        "sim-native-stream",
        vec![
            Reply::Document(streamed),
            Reply::Document(many),
            call("done", &json!({"summary": "ok"})),
        ],
        Scripted::new(vec![Approval::Run]),
        HOST_POLICY,
    )?;
    assert!(
        matches!(ran.ended.stop, Stop::EndTurn),
        "{:?}",
        ran.ended.stop
    );
    assert_eq!(member(&ran, "/results/0/exit_code")?, &json!(0));
    assert_eq!(
        turns(&ran, 1)?
            .get(2)
            .and_then(|turn| turn.get("tool_calls")),
        Some(&json!([{"id": "s1", "type": "function",
            "function": {"name": "shell", "arguments": "{\"command\":\"true\"}"}}]))
    );
    assert_eq!(turn_text(&ran, 2, 4)?, "(too many calls in one reply)");
    Ok(())
}
