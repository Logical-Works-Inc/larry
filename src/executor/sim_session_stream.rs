//! Streamed replies (larry#508, ADR 0239): a session asks every kind to stream, the person
//! hears the model's text as it lands, the events are gathered into the reply each kind's
//! parser already judges, so a seed seals one report however the reply arrived, and every
//! request names its provider's prompt-cache hints. Source: the OpenAI chat and Responses
//! streaming events, the Anthropic Messages stream events, the WHATWG server-sent events
//! format, CWE-20 (hostile input).

use std::sync::Arc;

use lgwks_std::json::{Map, Value, json};

use super::super::super::super::sim_gateway::{Cancel, Hold, Reply, Scripted, TestResult};
use super::super::super::{Approval, Stop};
use super::super::{HOST_POLICY, Ran, session_of};
use super::{call, sealed, seeded, steps};

/// One server-sent event block of `data`, named `event` when one is given.
fn block(event: Option<&str>, data: &Value) -> String {
    match event {
        Some(name) => format!("event: {name}\ndata: {data}\n\n"),
        None => format!("data: {data}\n\n"),
    }
}

/// An event block named `name` whose data is `members` with `type` set to that name, as
/// the Messages and Responses streams send each event.
fn typed(name: &str, members: Value) -> String {
    let mut object = if let Value::Object(object) = members {
        object
    } else {
        Map::new()
    };
    object.insert(String::from("type"), json!(name));
    block(Some(name), &Value::Object(object))
}

/// `text` cut at the character nearest its middle.
fn halves(text: &str) -> (String, String) {
    let middle = text.chars().count().div_euclid(2);
    (
        text.chars().take(middle).collect(),
        text.chars().skip(middle).collect(),
    )
}

/// The chat events of one step: its line of text, then its call in two pieces.
fn chat_events(said: &str, id: &str, tool: &str, head: &str, tail: &str) -> Vec<String> {
    let delta = |delta: Value| block(None, &json!({"choices": [{"index": 0, "delta": delta}]}));
    vec![
        delta(json!({"role": "assistant", "content": said})),
        delta(
            json!({"tool_calls": [{"index": 0, "id": id, "type": "function",
                                     "function": {"name": tool, "arguments": head}}]}),
        ),
        delta(json!({"tool_calls": [{"index": 0, "function": {"arguments": tail}}]})),
        block(
            None,
            &json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        ),
        String::from("data: [DONE]\n\n"),
    ]
}

/// The Messages events of one step: a text block, then a `tool_use` block whose input
/// arrives in two pieces.
fn messages_events(said: &str, id: &str, tool: &str, head: &str, tail: &str) -> Vec<String> {
    let delta = |index: u8, delta: Value| {
        typed(
            "content_block_delta",
            json!({"index": index, "delta": delta}),
        )
    };
    vec![
        typed(
            "message_start",
            json!({"message": {"id": "msg_1", "type": "message",
            "role": "assistant", "content": [], "model": "sim", "stop_reason": null}}),
        ),
        typed("ping", json!({})),
        typed(
            "content_block_start",
            json!({"index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        delta(0, json!({"type": "text_delta", "text": said})),
        typed("content_block_stop", json!({"index": 0})),
        typed(
            "content_block_start",
            json!({"index": 1,
            "content_block": {"type": "tool_use", "id": id, "name": tool, "input": {}}}),
        ),
        delta(1, json!({"type": "input_json_delta", "partial_json": head})),
        delta(1, json!({"type": "input_json_delta", "partial_json": tail})),
        typed("content_block_stop", json!({"index": 1})),
        typed(
            "message_delta",
            json!({"delta": {"stop_reason": "tool_use", "stop_sequence": null}}),
        ),
        typed("message_stop", json!({})),
    ]
}

/// The Responses events of step `at`: a text delta, then the completed response.
fn responses_events(said: &str, at: usize, id: &str, tool: &str, text: &str) -> Vec<String> {
    vec![
        started_response(),
        typed(
            "response.output_text.delta",
            json!({"output_index": 0, "delta": said}),
        ),
        typed(
            "response.completed",
            json!({"response": {
            "object": "response", "status": "completed", "output": [
                {"type": "message", "role": "assistant",
                 "content": [{"type": "output_text", "text": said}]},
                {"type": "function_call", "id": format!("fc_{at}"), "call_id": id,
                 "name": tool, "arguments": text, "status": "completed"}]}}),
        ),
    ]
}

/// The event a Responses stream opens with.
fn started_response() -> String {
    typed(
        "response.created",
        json!({"response": {"object": "response", "status": "in_progress", "output": []}}),
    )
}

/// Step `at` calling `tool` with `arguments`, as `kind` streams it.
fn streamed(kind: &str, at: usize, tool: &str, arguments: &Value) -> Vec<String> {
    let said = format!("step {at}: ");
    let text = arguments.to_string();
    let (head, tail) = halves(&text);
    let id = format!("call_{at}");
    match kind {
        "openai-chat" => chat_events(&said, &id, tool, &head, &tail),
        "anthropic-messages" => messages_events(&said, &id, tool, &head, &tail),
        _ => responses_events(&said, at, &id, tool, &text),
    }
}

/// `events` served as one stream, released at once.
fn stream(events: Vec<String>) -> Reply {
    Reply::Events { events, hold: None }
}

/// The member `name` of every request `ran` sent.
fn each<'r>(ran: &'r Ran, name: &str) -> Vec<Option<&'r Value>> {
    ran.requests
        .iter()
        .map(|request| request.get(name))
        .collect()
}

/// The cache hints the first request of an Anthropic session names: the system block, the
/// last tool and the newest turn are each a breakpoint.
fn assert_breakpoints(ran: &Ran) -> TestResult {
    let first = ran.requests.first().ok_or("one request")?;
    let marked = json!({"type": "ephemeral"});
    let system = first
        .get("system")
        .and_then(|system| system.get(0_usize))
        .and_then(|block| block.get("cache_control"));
    assert_eq!(system, Some(&marked), "the system block is a breakpoint");
    let tools = first
        .get("tools")
        .and_then(Value::as_array)
        .ok_or("tools")?;
    let last = tools.last().and_then(|tool| tool.get("cache_control"));
    assert_eq!(last, Some(&marked), "the last tool is a breakpoint");
    let turns = first
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("turns")?;
    let newest = turns
        .last()
        .and_then(|turn| turn.get("content"))
        .and_then(|content| content.get(0_usize))
        .and_then(|block| block.get("cache_control"));
    assert_eq!(newest, Some(&marked), "the newest turn is a breakpoint");
    Ok(())
}

/// The one prompt-cache key every request of an OpenAI-shaped session names.
fn assert_one_cache_key(ran: &Ran) -> TestResult {
    let keys = each(ran, "prompt_cache_key");
    let key = keys
        .first()
        .copied()
        .flatten()
        .and_then(Value::as_str)
        .ok_or("a cache key")?;
    assert_eq!(key.len(), 32, "{key}");
    assert!(key.bytes().all(|byte| byte.is_ascii_hexdigit()), "{key}");
    assert!(
        keys.iter()
            .all(|other| other.and_then(Value::as_str) == Some(key)),
        "every call names one key"
    );
    Ok(())
}

/// A seeded session streamed on each kind seals the report its whole chat replies seal,
/// the person hears every reply's text, and every request asks to stream and names its
/// kind's prompt-cache hints.
#[test]
fn sim_a_streamed_reply_seals_the_same_receipt_and_is_heard_first() -> TestResult {
    for seed in 0..4_u64 {
        let before = format!("alpha\nseed {seed}\n");
        let plan = steps(seed, &before)?;
        let whole = plan
            .iter()
            .map(|step| call(step.tool, &step.arguments))
            .collect();
        let reference = seeded("openai-chat", "sim-stream", whole, &before)?;
        for kind in ["openai-chat", "anthropic-messages", "openai-responses"] {
            let replies = plan
                .iter()
                .enumerate()
                .map(|(at, step)| stream(streamed(kind, at, step.tool, &step.arguments)))
                .collect();
            let ran = seeded(kind, "sim-stream", replies, &before)?;
            assert_eq!(
                sealed(&ran)?,
                sealed(&reference)?,
                "seed {seed} {kind}: one report"
            );
            let heard = ran.observer.drafts.concat();
            for at in 0..plan.len() {
                let line = format!("step {at}: ");
                assert!(heard.contains(&line), "{kind}: heard {heard:?}");
            }
            let asked = each(&ran, "stream");
            assert!(
                asked.iter().all(|stream| *stream == Some(&json!(true))),
                "{kind}"
            );
            if kind == "anthropic-messages" {
                assert_breakpoints(&ran)?;
            } else {
                assert_one_cache_key(&ran)?;
            }
        }
    }
    Ok(())
}

/// The gateway holds the rest of a reply until the person heard its first line: the
/// draft reaches the person before the reply ends.
#[test]
fn sim_the_first_line_is_heard_before_the_reply_ends() -> TestResult {
    let hold = Arc::new(Hold::default());
    let events = streamed("openai-chat", 0, "done", &json!({"summary": "ok"}));
    let reply = Reply::Events {
        events,
        hold: Some(Arc::clone(&hold)),
    };
    let person = Scripted::new(Vec::new()).holding(Arc::clone(&hold));
    let label = "sim-stream-first";
    let ran = session_of(
        "openai-chat",
        label,
        vec![reply],
        person,
        HOST_POLICY,
        |_| Ok(()),
    )?;
    assert!(
        matches!(ran.ended.stop, Stop::EndTurn),
        "{:?}",
        ran.ended.stop
    );
    assert!(
        hold.first_was_heard(),
        "the rest was sent before the first line was heard"
    );
    assert_eq!(
        ran.observer.drafts.first().map(String::as_str),
        Some("step 0: ")
    );
    Ok(())
}

/// A stream that tears, carries a tool input that is no JSON, or ends without its finish is
/// refused with nothing run, and a cancel heard mid-stream ends the call at once.
#[test]
fn sim_a_torn_or_unfinished_stream_runs_nothing_and_a_cancel_ends_it() -> TestResult {
    let torn = stream(vec![String::from("data: {\"choices\": [\n\n")]);
    let mut cut = streamed(
        "anthropic-messages",
        0,
        "shell",
        &json!({"command": "true"}),
    );
    // Only the input's second half names the command; its quotes arrive escaped.
    let whole = cut.len();
    cut.retain(|event| !event.contains("true"));
    assert_eq!(cut.len(), whole.saturating_sub(1), "one piece is cut");
    let unfinished = stream(vec![started_response()]);
    for (kind, reply, said) in [
        ("openai-chat", torn, "the stream chunk on line"),
        ("anthropic-messages", stream(cut), "tool input"),
        ("openai-responses", unfinished, "finish_reason absent"),
    ] {
        let person = Scripted::new(vec![Approval::Run]);
        let ran = session_of(
            kind,
            "sim-stream-torn",
            vec![reply],
            person,
            HOST_POLICY,
            |_| Ok(()),
        )?;
        let Stop::Refusal(ref reason) = ran.ended.stop else {
            return Err(format!("{kind}: {:?}", ran.ended.stop).into());
        };
        assert!(reason.contains(said), "{kind}: {reason}");
        assert!(ran.observer.started.is_empty(), "{kind}: nothing ran");
    }
    let hold = Arc::new(Hold::default());
    let reply = Reply::Events {
        events: streamed("openai-chat", 0, "shell", &json!({"command": "true"})),
        hold: Some(Arc::clone(&hold)),
    };
    let person = Scripted::cancelling(vec![Approval::Run], Cancel::OnDraft).holding(hold);
    let label = "sim-stream-cancel";
    let ran = session_of(
        "openai-chat",
        label,
        vec![reply],
        person,
        HOST_POLICY,
        |_| Ok(()),
    )?;
    assert!(
        matches!(ran.ended.stop, Stop::Cancelled),
        "{:?}",
        ran.ended.stop
    );
    assert!(
        ran.observer.started.is_empty(),
        "the call was cancelled before it ran"
    );
    Ok(())
}
