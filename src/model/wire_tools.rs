//! The tool members of the chat-completions shape (ADR 0178): the tools a
//! request offers, the turns that carry a call and its result, and the calls a
//! reply makes, whole or in stream chunks. Pure functions over JSON.

use std::collections::BTreeMap;

use lgwks_std::json::{Value, json};

use super::super::{Called, Link, Message, Tool, ToolCall};

/// Most calls one streamed reply assembles; any second one already refuses it.
const MAX_STREAMED_CALLS: usize = 16;

/// One turn as the chat shape carries it.
pub(super) fn chat_turn(turn: &Message) -> Value {
    match turn.link {
        Link::Plain => json!({ "role": turn.role.as_str(), "content": turn.content }),
        Link::Called(ref call) => json!({
            "role": turn.role.as_str(),
            "content": null,
            "tool_calls": [{
                "id": call.id,
                "type": "function",
                "function": { "name": call.name, "arguments": call.arguments },
            }],
        }),
        Link::Answered(ref id) => {
            json!({ "role": "tool", "tool_call_id": id, "content": turn.content })
        }
    }
}

/// The `tools` member offering each of `tools` as a function.
pub(super) fn declared(tools: &[Tool]) -> Value {
    Value::Array(
        tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    },
                })
            })
            .collect(),
    )
}

/// What a reply's first choice calls. A reply that finished with `tool_calls`
/// and names no call is torn, as is a `tool_calls` that is not a list.
pub(super) fn called(choice: &Value) -> Called {
    let member = at(choice, &["message", "tool_calls"]).filter(|member| !member.is_null());
    let calls: &[Value] = match member.map(Value::as_array) {
        None => &[],
        Some(Some(calls)) => calls,
        Some(None) => return Called::Torn,
    };
    match *calls {
        [] if text(choice, &["finish_reason"]) == Some("tool_calls") => Called::Torn,
        [] => Called::Nothing,
        [ref one] => match one_call(one) {
            Some(call) => Called::One(call),
            None => Called::Torn,
        },
        _ => Called::Several(calls.len()),
    }
}

/// The member at `path` under `value`.
fn at<'v>(value: &'v Value, path: &[&str]) -> Option<&'v Value> {
    path.iter()
        .try_fold(value, |value, &member| value.get(member))
}

/// The text of the member at `path` under `value`.
fn text<'v>(value: &'v Value, path: &[&str]) -> Option<&'v str> {
    at(value, path).and_then(Value::as_str)
}

/// One call with its id, name and arguments text, or `None` when one is missing.
fn one_call(call: &Value) -> Option<ToolCall> {
    let id = text(call, &["id"]).filter(|id| !id.is_empty())?;
    let name = text(call, &["function", "name"])?;
    let arguments = text(call, &["function", "arguments"])?;
    Some(ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments: arguments.to_owned(),
    })
}

/// The calls of a streamed reply, gathered from its chunks by their index: the
/// id and name arrive once, the arguments in pieces.
#[derive(Default)]
pub(super) struct Assembly {
    /// Each call's id, name and arguments so far.
    calls: BTreeMap<u64, [String; 3]>,
}

impl Assembly {
    /// Takes one chunk's `delta`, and says whether it carried part of a call. A
    /// part with no index belongs to no call, so it is left out.
    pub(super) fn absorb(&mut self, delta: &Value) -> bool {
        let Some(parts) = delta.get("tool_calls").and_then(Value::as_array) else {
            return false;
        };
        for part in parts {
            let Some(index) = part.get("index").and_then(Value::as_u64) else {
                continue;
            };
            if self.calls.len() >= MAX_STREAMED_CALLS && !self.calls.contains_key(&index) {
                continue;
            }
            let [ref mut id, ref mut name, ref mut arguments] =
                *self.calls.entry(index).or_default();
            let named = [
                (id, text(part, &["id"])),
                (name, text(part, &["function", "name"])),
            ];
            for (whole, piece) in named {
                if let Some(piece) = piece
                    && whole.is_empty()
                {
                    whole.push_str(piece);
                }
            }
            if let Some(piece) = text(part, &["function", "arguments"]) {
                arguments.push_str(piece);
            }
        }
        !parts.is_empty()
    }

    /// The `tool_calls` member the chunks add up to, `null` for none.
    pub(super) fn into_calls(self) -> Value {
        if self.calls.is_empty() {
            return Value::Null;
        }
        Value::Array(
            self.calls
                .into_values()
                .map(|[id, name, arguments]| {
                    json!({"id": id, "function": {"name": name, "arguments": arguments}})
                })
                .collect(),
        )
    }
}
