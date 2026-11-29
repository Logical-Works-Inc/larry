//! Native `tool_use` on an Anthropic Messages route (larry#713, ADR 0196): a
//! session offers its steps as tools with `input_schema`, takes `tool_use`
//! blocks back, answers each with a `tool_result` block and runs it through the
//! same gate and executor path as every other protocol, so one seed seals one
//! report. A block the session cannot read is refused by name and runs nothing.
//! Source: the Anthropic Messages `tools`, `tool_choice`, `tool_use` and
//! `tool_result` shapes, CWE-20 (hostile input) and CWE-770 (every bound holds).

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::super::super::super::session_turn::{SYSTEM, SYSTEM_TOOLS};
use super::super::super::super::sim_gateway::{Reply, Scripted, TestResult};
use super::super::super::{Approval, Stop};
use super::super::{HOST_POLICY, Ran, member, session_of};
use super::{call, sealed, steps};

/// A 200 Messages reply holding `content` and stopping for `stop`.
pub(super) fn message(content: &Value, stop: &str) -> Reply {
    Reply::Document(
        json!({"type": "message", "role": "assistant", "content": content, "stop_reason": stop})
            .to_string(),
    )
}

/// A `tool_use` block calling `name` with `input` under `id`.
pub(super) fn block(id: &str, name: &str, input: &Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

/// One `tool_use` reply calling `name` with `input`.
fn used(name: &str, input: &Value) -> Reply {
    message(&json!([block("toolu_one", name, input)]), "tool_use")
}

/// A session of `replies` on an Anthropic Messages route.
fn messages_session(label: &str, replies: Vec<Reply>, observer: Scripted) -> TestResult<Ran> {
    session_of(
        "anthropic-messages",
        label,
        replies,
        observer,
        HOST_POLICY,
        |_| Ok(()),
    )
}

/// The member `name` of the request at `at`.
fn asked<'r>(ran: &'r Ran, at: usize, name: &str) -> Option<&'r Value> {
    ran.requests.get(at)?.get(name)
}

/// The turns of the request at `at`.
fn turns(ran: &Ran, at: usize) -> TestResult<&Vec<Value>> {
    Ok(asked(ran, at, "messages")
        .and_then(Value::as_array)
        .ok_or("the request holds messages")?)
}

/// A seeded session driven once by chat `tool_calls` and once by Messages
/// `tool_use` blocks, some behind a thinking block and a preamble, seals one
/// report, shows the person the same steps and the model the same results, and
/// the Messages run speaks its shape: `input_schema` tools, then the
/// `tool_use` and its `tool_result` in the history.
#[test]
fn sim_tool_use_replies_seal_the_same_receipt_as_the_openai_calls() -> TestResult {
    for seed in 0..8_u64 {
        let before = format!("alpha\nseed {seed}\n");
        let mut rng = Seeded::from_seed(seed);
        let (mut chat, mut messages) = (Vec::new(), Vec::new());
        for (at, step) in steps(seed, &before)?.iter().enumerate() {
            chat.push(call(step.tool, &step.arguments));
            let mut content = Vec::new();
            if rng.below(2)? == 0 {
                content.push(json!({"type": "thinking", "thinking": "hm", "signature": "s"}));
                content.push(json!({"type": "text", "text": "I will do the next step."}));
            }
            content.push(block(&format!("toolu_{at}"), step.tool, &step.arguments));
            messages.push(message(&Value::Array(content), "tool_use"));
        }
        let run = |kind: &str, replies: Vec<Reply>| {
            session_of(
                kind,
                "sim-tool-use-same",
                replies,
                Scripted::new(vec![Approval::Run; 4]),
                HOST_POLICY,
                |work| Ok(std::fs::write(work.join("notes.txt"), &before)?),
            )
        };
        let native = run("anthropic-messages", messages)?;
        let openai = run("openai-chat", chat)?;
        assert_eq!(
            sealed(&native)?,
            sealed(&openai)?,
            "seed {seed}: one report"
        );
        assert_eq!(native.observer.started, openai.observer.started);
        assert_eq!(
            native.observer.observations, openai.observer.observations,
            "seed {seed}: the model is shown the same results"
        );
        assert_eq!(native.observer.messages, openai.observer.messages);
        assert_eq!(member(&native, "/session/stop")?, &json!("end_turn"));
        assert_eq!(member(&native, "/session/commands")?, &json!(1));
        assert_eq!(member(&native, "/session/edits")?, &json!(2));
        assert_eq!(member(&native, "/session/protocol")?, &json!("tools"));

        let offered = asked(&native, 0, "tools")
            .and_then(Value::as_array)
            .ok_or("the request offers tools")?;
        let chat_offered = asked(&openai, 0, "tools")
            .and_then(Value::as_array)
            .ok_or("the chat request offers tools")?;
        let want: Vec<Value> = chat_offered
            .iter()
            .filter_map(|tool| tool.get("function"))
            .map(|function| {
                json!({"name": function.get("name"), "description": function.get("description"),
                       "input_schema": function.get("parameters")})
            })
            .collect();
        assert_eq!(want.len(), 5);
        assert_eq!(offered, &want, "seed {seed}: the same five tools");
        assert!(asked(&native, 0, "tool_choice").is_none());
        assert_eq!(asked(&native, 0, "system"), Some(&json!(SYSTEM_TOOLS)));
        assert!(asked(&native, 0, "max_tokens").is_some());
        assert!(asked(&native, 0, "parallel_tool_calls").is_none());

        let history = turns(&native, 1)?;
        assert_eq!(history.len(), 3, "the task, the call, its result");
        assert_eq!(
            history.get(1),
            Some(&json!({"role": "assistant", "content": [
                block("toolu_0", "read", &json!({"path": "notes.txt"})),
            ]})),
            "seed {seed}: the model's own call"
        );
        assert_eq!(
            history.get(2),
            Some(&json!({"role": "user", "content": [{"type": "tool_result",
                "tool_use_id": "toolu_0", "content": native.observer.observations.first()}]})),
            "seed {seed}: answered under its id"
        );
    }
    Ok(())
}

/// A `tool_use` the session cannot read is refused by its exact reason, runs
/// nothing and never enters the history as a call with no result; a reply with
/// no text is kept as one the API accepts, and the model is asked again.
#[test]
fn sim_a_malformed_tool_use_is_refused_and_runs_nothing() -> TestResult {
    let run = json!({"command": "true"});
    let one = |block: Value| message(&json!([block]), "tool_use");
    let long_id = "i".repeat(129);
    let long = json!({"command": "x".repeat(8192)});
    let torn = "the call lacks an id, a name or its arguments text";
    let shape = "the arguments must be an object holding exactly the tool's member";
    let cases: Vec<(Reply, &str)> = vec![
        (
            one(json!({"type": "tool_use", "name": "shell", "input": run})),
            torn,
        ),
        (one(block("", "shell", &run)), torn),
        (one(block(&long_id, "shell", &run)), torn),
        (
            one(json!({"type": "tool_use", "id": "c", "input": run})),
            torn,
        ),
        (
            one(json!({"type": "tool_use", "id": "c", "name": "shell"})),
            torn,
        ),
        (
            message(&json!([{"type": "text", "text": "ok"}]), "tool_use"),
            torn,
        ),
        (message(&json!([]), "tool_use"), torn),
        (
            used("rm", &json!({})),
            "the tool is not shell, read, edit, apply_patch or done",
        ),
        (
            message(
                &Value::Array(
                    (0..17)
                        .map(|at| block(&format!("t{at}"), "shell", &run))
                        .collect(),
                ),
                "tool_use",
            ),
            "the reply made more than 16 calls; none ran",
        ),
        (used("shell", &json!("true")), shape),
        (used("shell", &json!({"command": "true", "more": 1})), shape),
        (
            used("shell", &json!({"command": 7})),
            "the value must be a string",
        ),
        (used("shell", &long), "the reply is over 8192 bytes"),
        (message(&json!([]), "end_turn"), "the reply is not JSON ("),
        (
            message(&json!([{"type": "text", "text": " \n "}]), "end_turn"),
            "the reply is not JSON (",
        ),
    ];
    for (bad, fault) in cases {
        let done = used("done", &json!({"summary": "gave up"}));
        let ran = messages_session(
            "sim-tool-use-torn",
            vec![bad, done],
            Scripted::new(vec![Approval::Run]),
        )?;
        assert!(
            matches!(ran.ended.stop, Stop::EndTurn),
            "{fault}: {:?}",
            ran.ended.stop
        );
        assert!(ran.observer.started.is_empty(), "{fault}: nothing started");
        assert_eq!(member(&ran, "/results")?, &json!([]), "{fault}");
        assert_eq!(member(&ran, "/changes")?, &json!([]), "{fault}");
        let history = turns(&ran, 1)?;
        let text = |at: usize| {
            history
                .get(at)
                .and_then(|turn| turn.get("content"))
                .and_then(Value::as_str)
                .ok_or("the turn is text")
        };
        assert!(
            !text(1)?.trim().is_empty(),
            "{fault}: the API takes no empty turn"
        );
        let told = text(2)?;
        assert!(
            told.starts_with(&format!("Your reply was refused: {fault}"))
                && told.ends_with(". Call a tool."),
            "{fault}: {told}"
        );
    }
    Ok(())
}

/// A block cut by the token limit ends the session as the model's refusal with
/// nothing run, and a gateway that refuses tools keeps the JSON protocol, with
/// no tool member on the request.
#[test]
fn sim_a_cut_tool_use_ends_and_a_refusing_messages_gateway_keeps_json() -> TestResult {
    let cut = message(
        &json!([block("c", "shell", &json!({"command": "true"}))]),
        "max_tokens",
    );
    let ran = messages_session("sim-tool-use-cut", vec![cut], Scripted::new(Vec::new()))?;
    assert_eq!(
        ran.ended.stop,
        Stop::Refusal(String::from(
            "model: the model did not finish its reply (finish_reason max_tokens)"
        ))
    );
    assert_eq!(member(&ran, "/results")?, &json!([]));

    let refused = Reply::Refused {
        status: 400,
        body: json!({"error": {"message": "tools: extra inputs are not permitted"}}).to_string(),
    };
    let said = |text: &str| message(&json!([{"type": "text", "text": text}]), "end_turn");
    let ran = messages_session(
        "sim-tool-use-refused",
        vec![
            refused,
            said("{\"command\":\"true\"}"),
            said("{\"done\":\"ok\"}"),
        ],
        Scripted::new(vec![Approval::Run]),
    )?;
    assert!(
        matches!(ran.ended.stop, Stop::EndTurn),
        "{:?}",
        ran.ended.stop
    );
    assert_eq!(member(&ran, "/session/protocol")?, &json!("json"));
    assert_eq!(member(&ran, "/session/commands")?, &json!(1));
    assert!(asked(&ran, 0, "tools").is_some(), "tools are offered first");
    assert!(asked(&ran, 1, "tools").is_none(), "then none");
    assert!(asked(&ran, 1, "tool_choice").is_none());
    assert_eq!(asked(&ran, 1, "system"), Some(&json!(SYSTEM)));
    Ok(())
}
