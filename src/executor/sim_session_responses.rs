//! Native function calls on an OpenAI Responses route (larry#714, ADR 0238): a
//! session offers its steps as `function` tools, takes `function_call` output
//! items back, answers each with a `function_call_output` input item and runs it
//! through the same gate and executor path as every other protocol, so one seed
//! seals one report. Source: the OpenAI Responses `tools`, `function_call` and
//! `function_call_output` shapes, CWE-20 (hostile input).

use lgwks_std::json::{Value, json};

use super::super::super::super::session_turn::SYSTEM_TOOLS;
use super::super::super::super::sim_gateway::{Reply, Scripted, TestResult};
use super::super::super::{Approval, Stop};
use super::super::{HOST_POLICY, Ran, member, session_of};
use super::{asked, call, offered_as, sealed, seeded, steps};

/// A Responses reply of `status` holding `output` items.
fn response(output: &Value, status: &str) -> Reply {
    Reply::Document(json!({"object": "response", "status": status, "output": output}).to_string())
}

/// A `function_call` item calling `name` with `arguments` under `id`.
fn item(id: &str, name: &str, arguments: &Value) -> Value {
    json!({"type": "function_call", "id": format!("fc_{id}"), "call_id": id,
           "name": name, "arguments": arguments.to_string(), "status": "completed"})
}

/// A session on a Responses route answered by `replies`, nothing in its folder.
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

/// A seeded session driven once by chat `tool_calls` and once by Responses
/// `function_call` items, some behind a reasoning item and a message, seals one
/// report and shows the person and the model the same steps; the Responses run
/// speaks its shape: flat `function` tools, then the call and its output in `input`.
#[test]
fn sim_responses_function_calls_seal_the_same_receipt_as_the_openai_calls() -> TestResult {
    for seed in 0..8_u64 {
        let before = format!("alpha\nseed {seed}\n");
        let (mut chat, mut native) = (Vec::new(), Vec::new());
        for (at, step) in steps(seed, &before)?.iter().enumerate() {
            chat.push(call(step.tool, &step.arguments));
            let mut output = Vec::new();
            if seed.wrapping_add(u64::try_from(at)?) % 2 == 0 {
                output.push(json!({"type": "reasoning", "id": "rs_1", "summary": []}));
                output.push(json!({"type": "message", "role": "assistant", "content": [
                    {"type": "output_text", "text": "I will do the next step."}]}));
            }
            output.push(item(&format!("call_{at}"), step.tool, &step.arguments));
            native.push(response(&Value::Array(output), "completed"));
        }
        let responses = seeded("openai-responses", "sim-responses-same", native, &before)?;
        let openai = seeded("openai-chat", "sim-responses-same", chat, &before)?;
        assert_eq!(
            sealed(&responses)?,
            sealed(&openai)?,
            "seed {seed}: one report"
        );
        assert_eq!(responses.observer.started, openai.observer.started);
        assert_eq!(
            responses.observer.observations, openai.observer.observations,
            "seed {seed}: the model is shown the same results"
        );
        assert_eq!(member(&responses, "/session/protocol")?, &json!("tools"));
        assert_eq!(member(&responses, "/session/stop")?, &json!("end_turn"));
        let (offered, want) = offered_as(&responses, &openai, |function| {
            json!({"type": "function", "name": function.get("name"),
                   "description": function.get("description"),
                   "parameters": function.get("parameters")})
        })?;
        assert_eq!(offered, want, "seed {seed}: the same five tools, flat");
        let input = asked(&responses, 1, "input")
            .and_then(Value::as_array)
            .ok_or("the request holds input")?;
        assert_eq!(
            input.len(),
            4,
            "the system turn, the task, the call, its output"
        );
        assert_eq!(
            input.first().and_then(|turn| turn.get("content")),
            Some(&json!(SYSTEM_TOOLS))
        );
        assert_eq!(
            input.get(2),
            Some(
                &json!({"type": "function_call", "call_id": "call_0", "name": "read",
                         "arguments": json!({"path": "notes.txt"}).to_string()})
            ),
            "seed {seed}: the model's own call"
        );
        assert_eq!(
            input.get(3),
            Some(&json!({"type": "function_call_output", "call_id": "call_0",
                         "output": responses.observer.observations.first()})),
            "seed {seed}: answered under its id"
        );
    }
    Ok(())
}

/// A `function_call` the session cannot read is refused and runs nothing, and a
/// reply the model did not finish ends the session as a refusal.
#[test]
fn sim_a_torn_function_call_runs_nothing_and_an_incomplete_reply_refuses() -> TestResult {
    let torn = response(
        &json!([{"type": "function_call", "name": "shell", "arguments": "{}"}]),
        "completed",
    );
    let done = response(
        &json!([item("d", "done", &json!({"summary": "gave up"}))]),
        "completed",
    );
    let approve = Scripted::new(vec![Approval::Run]);
    let ran = responses_session("sim-responses-torn", vec![torn, done], approve)?;
    assert!(
        matches!(ran.ended.stop, Stop::EndTurn),
        "{:?}",
        ran.ended.stop
    );
    assert!(ran.observer.started.is_empty(), "nothing started");
    assert_eq!(member(&ran, "/results")?, &json!([]));

    let cut = response(
        &json!([item("c", "shell", &json!({"command": "true"}))]),
        "incomplete",
    );
    let ran = responses_session("sim-responses-cut", vec![cut], Scripted::new(Vec::new()))?;
    assert_eq!(
        ran.ended.stop,
        Stop::Refusal(String::from(
            "model: the model did not finish its reply (finish_reason incomplete)"
        ))
    );
    assert_eq!(member(&ran, "/results")?, &json!([]));
    Ok(())
}
