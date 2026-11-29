//! The tool members of the chat-completions shape (ADR 0185), of the Anthropic
//! Messages shape (ADR 0196) and of the OpenAI Responses shape (larry#714): the
//! tools a request offers, the turns that carry a call and its result, and the
//! calls a reply makes, whole or, for chat, in stream chunks. Pure functions
//! over JSON.

use std::collections::BTreeMap;

use lgwks_std::json::{self, Value, json};

use super::super::{Called, Link, MAX_CALLS, Message, Tool, ToolCall};

/// Most calls one streamed reply assembles: one past [`MAX_CALLS`], so a reply
/// over the bound is seen to be.
const MAX_STREAMED_CALLS: usize = MAX_CALLS + 1;

/// Most bytes of Responses output items kept to go back with one call. Past it
/// the call goes back alone, so a gateway's reasoning cannot grow the history
/// without bound.
const MAX_ITEM_BYTES: usize = 65_536;

/// One turn as the chat shape carries it.
pub(super) fn chat_turn(turn: &Message) -> Value {
    match turn.link {
        Link::Plain => json!({ "role": turn.role.as_str(), "content": turn.content }),
        Link::Called(ref calls) => {
            let calls: Vec<Value> = calls
                .iter()
                .map(|call| {
                    json!({
                        "id": call.id,
                        "type": "function",
                        "function": { "name": call.name, "arguments": call.arguments },
                    })
                })
                .collect();
            json!({ "role": turn.role.as_str(), "content": null, "tool_calls": calls })
        }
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
    let member = choice
        .get("message")
        .and_then(|message| message.get("tool_calls"))
        .filter(|member| !member.is_null());
    let calls: &[Value] = match member.map(Value::as_array) {
        None => &[],
        Some(Some(calls)) => calls,
        Some(None) => return Called::Torn,
    };
    if calls.is_empty() && text(choice, &["finish_reason"]) == Some("tool_calls") {
        return Called::Torn;
    }
    made(calls, one_call)
}

/// What the call members `calls` add up to, each read by `read`: one member a
/// call cannot be read from tears the whole reply.
fn made<T>(calls: &[T], read: impl Fn(&T) -> Option<ToolCall>) -> Called {
    if calls.len() > MAX_CALLS {
        return Called::TooMany;
    }
    let Some(mut calls) = calls.iter().map(read).collect::<Option<Vec<ToolCall>>>() else {
        return Called::Torn;
    };
    if calls.len() > 1 {
        return Called::Several(calls);
    }
    match calls.pop() {
        Some(call) => Called::One(call),
        None => Called::Nothing,
    }
}

/// The Messages list of `turns`, none of them a system turn: text, the
/// `tool_use` blocks of the model's calls, and the `tool_result` blocks that
/// answer them, which ride together in one user turn as the API requires.
pub(super) fn messages_turns<'m>(turns: impl Iterator<Item = &'m Message>) -> Vec<Value> {
    let mut list = Vec::new();
    let mut results = Vec::new();
    for turn in turns {
        let content = match turn.link {
            Link::Answered(ref id) => {
                results.push(
                    json!({ "type": "tool_result", "tool_use_id": id, "content": turn.content }),
                );
                continue;
            }
            Link::Plain => json!(turn.content),
            Link::Called(ref calls) => Value::Array(calls.iter().map(use_block).collect()),
        };
        close_results(&mut list, &mut results);
        list.push(json!({ "role": turn.role.as_str(), "content": content }));
    }
    close_results(&mut list, &mut results);
    list
}

/// Ends the user turn of the results gathered so far, when there are any.
fn close_results(list: &mut Vec<Value>, results: &mut Vec<Value>) {
    if !results.is_empty() {
        list.push(json!({ "role": "user", "content": std::mem::take(results) }));
    }
}

/// The `tool_use` block of one call.
fn use_block(call: &ToolCall) -> Value {
    json!({
        "type": "tool_use",
        "id": call.id,
        "name": call.name,
        "input": input_of(&call.arguments),
    })
}

/// A call's arguments as the object its block carried. Only a call whose
/// arguments parsed is ever sent back, so text that does not parse goes as a
/// string, which the gateway refuses by name.
fn input_of(arguments: &str) -> Value {
    match json::from_str::<Value>(arguments) {
        Ok(input) => input,
        Err(_unparsed) => json!(arguments),
    }
}

/// The Messages `tools` member: each of `tools` with its arguments' schema.
pub(super) fn declared_inputs(tools: &[Tool]) -> Value {
    Value::Array(
        tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.parameters,
                })
            })
            .collect(),
    )
}

/// What a Messages reply's blocks call. A reply that stopped for `tool_use` and
/// holds no such block is torn.
pub(super) fn used(stop_reason: &str, blocks: &[Value]) -> Called {
    let uses: Vec<&Value> = blocks
        .iter()
        .filter(|block| text(block, &["type"]) == Some("tool_use"))
        .collect();
    if uses.is_empty() && stop_reason == "tool_use" {
        return Called::Torn;
    }
    made(&uses, |block| one_use(block))
}

/// One `tool_use` block with its id, name and input, or `None` when one is
/// missing.
fn one_use(block: &Value) -> Option<ToolCall> {
    Some(ToolCall {
        id: text(block, &["id"])?.to_owned(),
        name: text(block, &["name"])?.to_owned(),
        arguments: block.get("input")?.to_string(),
        items: Vec::new(),
    })
}

/// The Responses `input` of `turns`: text turns by role, each call as the items
/// it was made with, and the `function_call_output` that answers it.
pub(super) fn input_items(turns: &[Message]) -> Vec<Value> {
    let mut list = Vec::with_capacity(turns.len());
    for turn in turns {
        match turn.link {
            Link::Plain => {
                list.push(json!({ "role": turn.role.as_str(), "content": turn.content }));
            }
            Link::Called(ref calls) => list.extend(calls.iter().flat_map(call_items)),
            Link::Answered(ref id) => list.push(
                json!({ "type": "function_call_output", "call_id": id, "output": turn.content }),
            ),
        }
    }
    list
}

/// The items that send `call` back: the ones it was made with, its item taking
/// the arguments the history keeps, or a bare `function_call` item when none
/// were kept. A bare item names no item id, which the API ties to reasoning.
fn call_items(call: &ToolCall) -> Vec<Value> {
    let mut items = call.items.clone();
    match items.last_mut().and_then(Value::as_object_mut) {
        Some(made) => {
            made.insert(String::from("arguments"), json!(call.arguments));
        }
        None => items.push(json!({
            "type": "function_call",
            "call_id": call.id,
            "name": call.name,
            "arguments": call.arguments,
        })),
    }
    items
}

/// The Responses `tools` member: each of `tools` as a flat function. Not strict,
/// because strict mode rewrites the schemas the other shapes send.
pub(super) fn declared_functions(tools: &[Tool]) -> Value {
    Value::Array(
        tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                    "strict": false,
                })
            })
            .collect(),
    )
}

/// What a Responses reply's output items call: each `function_call` item with
/// the items before it since the call before. Items after the last call answer
/// nothing and are not kept.
pub(super) fn output_calls(outputs: &[Value]) -> Called {
    let is_call = |item: &Value| text(item, &["type"]) == Some("function_call");
    let segments: Vec<&[Value]> = outputs
        .split_inclusive(is_call)
        .filter(|segment| segment.last().is_some_and(is_call))
        .collect();
    made(&segments, |segment| one_item(segment))
}

/// The call that ends `segment`, with its call id, name and arguments text, or
/// `None` when one is missing.
fn one_item(segment: &[Value]) -> Option<ToolCall> {
    let item = segment.last()?;
    let id = text(item, &["call_id"])?.to_owned();
    let name = text(item, &["name"])?.to_owned();
    let arguments = text(item, &["arguments"])?.to_owned();
    let mut items = segment.to_vec();
    items.last_mut()?.as_object_mut()?.remove("arguments");
    let bytes = items.iter().fold(0_usize, |bytes, item| {
        bytes.saturating_add(item.to_string().len())
    });
    if bytes > MAX_ITEM_BYTES {
        items.clear();
    }
    Some(ToolCall {
        id,
        name,
        arguments,
        items,
    })
}

/// The text of the member at `path` under `value`.
fn text<'v>(value: &'v Value, path: &[&str]) -> Option<&'v str> {
    path.iter()
        .try_fold(value, |value, &member| value.get(member))
        .and_then(Value::as_str)
}

/// One call with its id, name and arguments text, or `None` when one is missing.
fn one_call(call: &Value) -> Option<ToolCall> {
    let id = text(call, &["id"])?;
    let name = text(call, &["function", "name"])?;
    let arguments = text(call, &["function", "arguments"])?;
    Some(ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments: arguments.to_owned(),
        items: Vec::new(),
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
    /// Takes the `tool_calls` parts of one chunk's delta. A part with no index
    /// belongs to no call, so it is left out.
    pub(super) fn absorb(&mut self, parts: &[Value]) {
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
                if let Some(piece) = piece.filter(|_| whole.is_empty()) {
                    whole.push_str(piece);
                }
            }
            if let Some(piece) = text(part, &["function", "arguments"]) {
                arguments.push_str(piece);
            }
        }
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
