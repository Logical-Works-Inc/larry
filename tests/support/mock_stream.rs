//! The seeded mock endpoint's streamed answer (larry#508): a request that asks to stream gets
//! its reply as the server-sent events its provider path speaks, carrying exactly the
//! reply's text, calls, finish and usage, so a streamed session reads the same completion a
//! whole one does. Sources: the OpenAI chat-completions and Responses streaming events, the
//! Anthropic Messages streaming events. Test support, never linked into a shipped binary.

use lgwks_std::json::{self, Map, Value, json};

use super::Failure;

/// The content type a streamed answer names.
pub(crate) const EVENT_STREAM: &str = "text/event-stream";

/// `good`, a whole reply for `path`, as that path's event stream.
pub(crate) fn events(path: &str, good: &[u8]) -> Result<Vec<u8>, Failure> {
    let reply = json::from_slice::<Value>(good)?;
    let mut out = String::new();
    match path {
        "/v1/messages" => messages(&reply, &mut out)?,
        "/v1/responses" => responses(&reply, &mut out)?,
        _ => chat(&reply, &mut out)?,
    }
    Ok(out.into_bytes())
}

/// Appends one event: its `name` line when it has one, then its data.
fn push(out: &mut String, name: Option<&str>, data: &Value) {
    if let Some(name) = name {
        out.push_str("event: ");
        out.push_str(name);
        out.push('\n');
    }
    out.push_str("data: ");
    out.push_str(&data.to_string());
    out.push_str("\n\n");
}

/// A chat reply as one delta chunk, one finish chunk carrying the usage, then `[DONE]`.
fn chat(reply: &Value, out: &mut String) -> Result<(), Failure> {
    let choice = reply
        .get("choices")
        .and_then(|choices| choices.get(0_usize))
        .ok_or(Failure::Table)?;
    let message = choice.get("message").ok_or(Failure::Table)?;
    let mut delta = Map::new();
    delta.insert(String::from("role"), json!("assistant"));
    if let Some(content) = message.get("content").filter(|content| content.is_string()) {
        delta.insert(String::from("content"), content.clone());
    }
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        let indexed = calls
            .iter()
            .enumerate()
            .map(|(at, call)| {
                let mut call = call.clone();
                if let Some(object) = call.as_object_mut() {
                    object.insert(String::from("index"), json!(at));
                }
                call
            })
            .collect();
        delta.insert(String::from("tool_calls"), Value::Array(indexed));
    }
    let head = json!({"id": reply.get("id"), "object": "chat.completion.chunk",
        "model": reply.get("model"), "choices": [{"index": 0, "delta": Value::Object(delta)}]});
    push(out, None, &head);
    let mut last = Map::new();
    last.insert(String::from("index"), json!(0));
    last.insert(String::from("delta"), json!({}));
    if let Some(reason) = choice.get("finish_reason") {
        last.insert(String::from("finish_reason"), reason.clone());
    }
    let mut tail = Map::new();
    tail.insert(
        String::from("choices"),
        Value::Array(vec![Value::Object(last)]),
    );
    if let Some(usage) = reply.get("usage") {
        tail.insert(String::from("usage"), usage.clone());
    }
    push(out, None, &Value::Object(tail));
    out.push_str("data: [DONE]\n\n");
    Ok(())
}

/// A Messages reply as its start, each block's start, delta and stop, its delta and stop.
fn messages(reply: &Value, out: &mut String) -> Result<(), Failure> {
    let mut start = reply.as_object().ok_or(Failure::Table)?.clone();
    let blocks = match start.remove("content") {
        Some(Value::Array(blocks)) => blocks,
        _ => return Err(Failure::Table),
    };
    let stop = start.remove("stop_reason").ok_or(Failure::Table)?;
    let usage = start.remove("usage");
    start.insert(String::from("content"), json!([]));
    push(
        out,
        Some("message_start"),
        &json!({"type": "message_start", "message": Value::Object(start)}),
    );
    for (at, block) in blocks.iter().enumerate() {
        let kind = block.get("type").and_then(Value::as_str);
        let (opened, delta) = match kind {
            Some("text") => (
                json!({"type": "text", "text": ""}),
                json!({"type": "text_delta", "text": block.get("text")}),
            ),
            Some("tool_use") => (
                json!({"type": "tool_use", "id": block.get("id"), "name": block.get("name"),
                       "input": {}}),
                json!({"type": "input_json_delta",
                       "partial_json": block.get("input").ok_or(Failure::Table)?.to_string()}),
            ),
            _ => return Err(Failure::Table),
        };
        let started = json!({"type": "content_block_start", "index": at, "content_block": opened});
        push(out, Some("content_block_start"), &started);
        let delta = json!({"type": "content_block_delta", "index": at, "delta": delta});
        push(out, Some("content_block_delta"), &delta);
        let stopped = json!({"type": "content_block_stop", "index": at});
        push(out, Some("content_block_stop"), &stopped);
    }
    let mut last = Map::new();
    last.insert(String::from("type"), json!("message_delta"));
    last.insert(String::from("delta"), json!({"stop_reason": stop}));
    if let Some(usage) = usage {
        last.insert(String::from("usage"), usage);
    }
    push(out, Some("message_delta"), &Value::Object(last));
    push(out, Some("message_stop"), &json!({"type": "message_stop"}));
    Ok(())
}

/// A Responses reply as one text delta per output text, then its completed event.
fn responses(reply: &Value, out: &mut String) -> Result<(), Failure> {
    let outputs = reply
        .get("output")
        .and_then(Value::as_array)
        .ok_or(Failure::Table)?;
    let texts = outputs
        .iter()
        .filter_map(|output| output.get("content").and_then(Value::as_array))
        .flatten()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("output_text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str));
    for text in texts {
        let delta = json!({"type": "response.output_text.delta", "delta": text});
        push(out, Some("response.output_text.delta"), &delta);
    }
    let done = json!({"type": "response.completed", "response": reply});
    push(out, Some("response.completed"), &done);
    Ok(())
}
