//! Native function calls on an OpenAI Responses route (larry#714): a session
//! offers its steps as flat function tools, takes `function_call` items back,
//! answers each with a `function_call_output` item and runs it through the same
//! gate and executor path as the JSON reply, so one seed seals one report. The
//! items a reply made its call with, reasoning among them, go back as they came.
//! A call the session cannot read is refused by name and runs nothing, and a
//! gateway that refuses tools keeps the JSON protocol.
//! Source: the OpenAI Responses `tools`, `function_call`, `reasoning` and
//! `function_call_output` shapes, CWE-20 (hostile input) and CWE-770 (every
//! bound holds).

use std::path::Path;

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::super::super::super::session_turn::{SYSTEM, SYSTEM_TOOLS};
use super::super::super::super::sim_gateway::{Reply, Scripted, TestResult};
use super::super::super::{Approval, Stop};
use super::super::{HOST_POLICY, Ran, member, session_in, session_of};
use super::{sealed, steps};

/// A 200 completed Responses reply whose output is `items`.
pub(super) fn response(items: &Value) -> Reply {
    Reply::Document(
        json!({"object": "response", "status": "completed", "output": items}).to_string(),
    )
}

/// A `function_call` item calling `name` with the text `arguments` under `id`.
pub(super) fn function_call(id: &str, name: &str, arguments: &str) -> Value {
    json!({"type": "function_call", "id": format!("fc_{id}"), "call_id": id,
           "name": name, "arguments": arguments, "status": "completed"})
}

/// A reasoning item holding `sealed`.
fn reasoning(sealed: &str) -> Value {
    json!({"type": "reasoning", "id": format!("rs_{sealed}"), "summary": [],
           "encrypted_content": sealed})
}

/// The item that answers the call `id` with `output`.
fn output(id: &str, output: &str) -> Value {
    json!({"type": "function_call_output", "call_id": id, "output": output})
}

/// A session of `replies` on an OpenAI Responses route.
fn responses_session(label: &str, replies: Vec<Reply>, observer: Scripted) -> TestResult<Ran> {
    session_of(
        "openai-responses",
        label,
        replies,
        observer,
        HOST_POLICY,
        |_| Ok(()),
    )
}

/// The `input` items of the request at `at`.
pub(super) fn input(ran: &Ran, at: usize) -> TestResult<&Vec<Value>> {
    Ok(ran
        .requests
        .get(at)
        .and_then(|request| request.get("input"))
        .and_then(Value::as_array)
        .ok_or("the request holds input items")?)
}

/// A done call under `id`.
fn done(id: &str, summary: &str) -> Reply {
    let arguments = json!({"summary": summary}).to_string();
    response(&json!([function_call(id, "done", &arguments)]))
}

/// A seeded session driven once by JSON replies and once by `function_call`
/// items, some behind reasoning and a preamble, seals one report, shows the
/// person the same steps and the model the same results, and the Responses run
/// speaks its shape: flat tools that are not strict, nothing stored at the
/// gateway, then the reply's items and the `function_call_output` in the input.
#[test]
fn sim_responses_function_calls_seal_the_same_receipt_as_the_json_path() -> TestResult {
    for seed in 0..8_u64 {
        let before = format!("alpha\nseed {seed}\n");
        let mut rng = Seeded::from_seed(seed);
        let (mut native, mut replied) = (Vec::new(), Vec::new());
        for (at, step) in steps(seed, &before)?.iter().enumerate() {
            let mut items = Vec::new();
            if rng.below(2)? == 0 {
                items.push(reasoning(&format!("enc{seed}x{at}")));
            }
            if rng.below(2)? == 0 {
                items.push(json!({"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": "I will do the next step."}]}));
            }
            let arguments = step.arguments.to_string();
            items.push(function_call(&format!("call_{at}"), step.tool, &arguments));
            native.push(response(&Value::Array(items.clone())));
            replied.push(items);
        }
        let seeded = |work: &Path| Ok(std::fs::write(work.join("notes.txt"), &before)?);
        let called = session_of(
            "openai-responses",
            "sim-responses-same",
            native,
            Scripted::new(vec![Approval::Run; 4]),
            HOST_POLICY,
            seeded,
        )?;
        let said = steps(seed, &before)?
            .iter()
            .map(|step| Reply::from(step.said.clone()))
            .collect();
        let json_path = session_in(
            "sim-responses-same",
            said,
            Scripted::new(vec![Approval::Run; 4]),
            HOST_POLICY,
            seeded,
        )?;
        assert_eq!(
            sealed(&called)?,
            sealed(&json_path)?,
            "seed {seed}: one report"
        );
        assert_eq!(called.observer.started, json_path.observer.started);
        assert_eq!(
            called.observer.observations, json_path.observer.observations,
            "seed {seed}: the model is shown the same results"
        );
        assert_eq!(called.observer.messages, json_path.observer.messages);
        assert_eq!(member(&called, "/session/stop")?, &json!("end_turn"));
        assert_eq!(member(&called, "/session/commands")?, &json!(1));
        assert_eq!(member(&called, "/session/reads")?, &json!(1));
        assert_eq!(member(&called, "/session/edits")?, &json!(2));
        assert_eq!(member(&called, "/session/protocol")?, &json!("tools"));

        let first = called.requests.first().ok_or("a first request")?;
        let offered: Vec<&str> = first
            .get("tools")
            .and_then(Value::as_array)
            .ok_or("the request offers tools")?
            .iter()
            .filter(|tool| {
                tool.get("type") == Some(&json!("function"))
                    && tool.get("strict") == Some(&json!(false))
                    && tool.get("parameters").is_some()
            })
            .filter_map(|tool| tool.get("name")?.as_str())
            .collect();
        assert_eq!(offered, ["shell", "read", "edit", "apply_patch", "done"]);
        assert_eq!(first.get("store"), Some(&json!(false)));
        assert!(first.get("tool_choice").is_none(), "several are allowed");
        assert_eq!(
            input(&called, 0)?.first(),
            Some(&json!({"role": "system", "content": SYSTEM_TOOLS}))
        );

        let mut expected = replied.first().ok_or("a first reply")?.clone();
        let observed = called.observer.observations.first().ok_or("a result")?;
        expected.push(output("call_0", observed));
        assert_eq!(
            input(&called, 1)?.get(2..),
            Some(expected.as_slice()),
            "seed {seed}: the reply's items as they came, then the result"
        );
    }
    Ok(())
}

/// A call item the session cannot read is refused, runs nothing, asks the
/// person nothing and never enters the history as a call with no result; a
/// reasoning item past the replay bound is left out and its call still answered.
#[test]
fn sim_a_torn_or_oversized_responses_item_stays_bounded() -> TestResult {
    let arguments = json!({"command": "true"}).to_string();
    let torn = [
        json!({"type": "function_call", "name": "shell", "arguments": arguments}),
        json!({"type": "function_call", "call_id": "c", "arguments": arguments}),
        json!({"type": "function_call", "call_id": "c", "name": "shell"}),
        json!({"type": "function_call", "call_id": "c", "name": "shell",
               "arguments": {"command": "true"}}),
    ];
    for item in torn {
        let ran = responses_session(
            "sim-responses-torn",
            vec![response(&json!([item])), done("call_done", "gave up")],
            Scripted::new(vec![Approval::Run]),
        )?;
        assert!(ran.observer.started.is_empty(), "{item}: nothing started");
        assert_eq!(member(&ran, "/results")?, &json!([]), "{item}");
        let history = input(&ran, 1)?;
        assert!(
            history.iter().all(|turn| turn.get("call_id").is_none()),
            "{item}: no call is echoed without a result"
        );
        assert_eq!(
            history.last().and_then(|turn| turn.get("content")),
            Some(&json!(
                "Your reply was refused: the call lacks an id, a name or its arguments text. \
                 Call a tool."
            )),
            "{item}"
        );
    }
    for (bytes, kept) in [(60_000_usize, 2_usize), (70_000, 1)] {
        let thought = json!({"type": "reasoning", "id": "rs_big", "summary": [],
                             "encrypted_content": "r".repeat(bytes)});
        let items = json!([thought, function_call("call_big", "shell", &arguments)]);
        let ran = responses_session(
            "sim-responses-big",
            vec![response(&items), done("call_done", "ok")],
            Scripted::new(vec![Approval::Run]),
        )?;
        assert_eq!(member(&ran, "/session/commands")?, &json!(1), "{bytes}");
        let history = input(&ran, 1)?;
        assert_eq!(history.len(), kept.saturating_add(3), "{bytes}");
        let call = history.get(kept.saturating_add(1)).ok_or("the call")?;
        assert_eq!(call.get("call_id"), Some(&json!("call_big")), "{bytes}");
        assert_eq!(call.get("arguments"), Some(&json!(arguments)), "{bytes}");
        assert_eq!(
            call.get("id").is_some(),
            kept == 2,
            "{bytes}: an item id goes back only with the reasoning it names"
        );
    }
    Ok(())
}

/// A Responses route whose gateway refuses tools is asked again in the JSON
/// protocol with no tools, and the report names that protocol.
#[test]
fn sim_a_responses_gateway_that_refuses_tools_keeps_the_json_protocol() -> TestResult {
    let refused = Reply::Refused {
        status: 400,
        body: String::from("{\"error\":{\"message\":\"unknown parameter: tools\"}}"),
    };
    let said = response(&json!([{"type": "message", "content": [
        {"type": "output_text", "text": "{\"done\":\"ok\"}"},
    ]}]));
    let ran = responses_session(
        "sim-responses-refused",
        vec![refused, said],
        Scripted::new(Vec::new()),
    )?;
    assert!(
        matches!(ran.ended.stop, Stop::EndTurn),
        "{:?}",
        ran.ended.stop
    );
    let asked = |at: usize| ran.requests.get(at).and_then(|asked| asked.get("tools"));
    assert!(asked(0).is_some(), "tools are offered first");
    assert!(asked(1).is_none(), "then none");
    assert_eq!(
        input(&ran, 1)?.first(),
        Some(&json!({"role": "system", "content": SYSTEM}))
    );
    assert_eq!(member(&ran, "/session/protocol")?, &json!("json"));
    Ok(())
}
