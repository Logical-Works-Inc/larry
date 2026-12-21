//! A reply streamed as server-sent events (larry#508, ADR 0239). [`heard`] turns a request
//! into one that asks its kind to stream and names the provider's prompt-cache hints;
//! [`Gather`] reads the events as they land, hands back the text the model is writing so a
//! person sees it at once, and rebuilds the reply document the kind's parser in
//! `super::wire` already judges, so one parser decides finish, usage and calls however the
//! reply arrived. Sources: the OpenAI chat-completions and Responses streaming events, the
//! Anthropic Messages streaming events and prompt-caching breakpoints, the WHATWG
//! server-sent events format.

use lgwks_std::json::{self, Map, Value, json};

use super::route::Kind;
use super::{MAX_REPLY_BYTES, ModelError, wire};

/// The status a stream's own `error` event is read as: the gateway failed after it began
/// to answer, which is a 5xx the retry policy may send again.
const STREAM_FAILED: u16 = 502;

/// The SSE framing each stored chat chunk carries: `data: ` and the blank line after it.
const CHAT_FRAMING_BYTES: usize = "data: ".len() + "\n\n".len();

/// The most content blocks one Messages reply may declare.
const MAX_MESSAGE_BLOCKS: usize = 1024;

/// The characters of the prompt-cache key: 128 bits of the tenant and route digest.
const CACHE_KEY_CHARS: usize = 32;

/// Whether `adding` more bytes to the `held` bytes of one reply stays within
/// [`MAX_REPLY_BYTES`]: the one owner of that bound, read whole or gathered from events.
pub(super) const fn fits(held: usize, adding: usize) -> bool {
    held.saturating_add(adding) <= MAX_REPLY_BYTES
}

/// The prompt-cache key of `tenant` on `route`: requests of one tenant and route share a
/// cache, and no two tenants do, as their prompt prefixes never are (larry#230).
pub(super) fn cache_key(tenant: &str, route: &str) -> String {
    let named = format!("larry.prompt-cache.v1\0{tenant}\0{route}");
    lgwks_std::hash::blake3(named.as_bytes())
        .to_hex()
        .chars()
        .take(CACHE_KEY_CHARS)
        .collect()
}

/// The body of a request of `kind` holding `object` that asks to stream and names the
/// kind's prompt-cache hints: `key` on the OpenAI shapes, which also asks a chat stream to
/// report its usage, and on Messages a breakpoint on the system block, the last tool and
/// the newest turn, so each turn reads the conversation before it from the cache.
pub(super) fn heard(kind: Kind, mut object: Map, key: &str) -> Vec<u8> {
    object.insert(String::from("stream"), json!(true));
    match kind {
        Kind::OpenAiChat => {
            object.insert(
                String::from("stream_options"),
                json!({"include_usage": true}),
            );
            object.insert(String::from("prompt_cache_key"), json!(key));
        }
        Kind::OpenAiResponses => {
            object.insert(String::from("prompt_cache_key"), json!(key));
        }
        Kind::AnthropicMessages => breakpoints(&mut object),
    }
    Value::Object(object).to_string().into_bytes()
}

/// Marks the Messages request `object`'s cache breakpoints, three of the four it may hold.
fn breakpoints(object: &mut Map) {
    if let Some(system) = object.get_mut("system") {
        mark_last(system);
    }
    if let Some(tools) = object.get_mut("tools") {
        mark_last(tools);
    }
    let newest = object
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .and_then(|turns| turns.last_mut())
        .and_then(|turn| turn.get_mut("content"));
    if let Some(content) = newest {
        mark_last(content);
    }
}

/// Marks the last block of `member`, a text member first made one text block.
fn mark_last(member: &mut Value) {
    if let Some(text) = member.as_str() {
        *member = json!([{"type": "text", "text": text}]);
    }
    if let Some(block) = member.as_array_mut().and_then(|blocks| blocks.last_mut()) {
        mark(block);
    }
}

/// Marks one block or tool as a cache breakpoint.
fn mark(block: &mut Value) {
    if let Some(object) = block.as_object_mut() {
        object.insert(String::from("cache_control"), json!({"type": "ephemeral"}));
    }
}

/// One streamed reply as its events land.
#[derive(Debug)]
pub(super) struct Gather {
    /// The shape the events have.
    kind: Kind,
    /// Event data taken so far, in bytes, bounded by [`MAX_REPLY_BYTES`].
    taken: usize,
    /// A chat stream as the chat parser reads a streamed body.
    chat: String,
    /// A Messages stream's message, from `message_start` and each `message_delta`.
    message: Option<Map>,
    /// Its content blocks, in index order.
    blocks: Vec<Value>,
    /// Each block's tool input text, joined from its `input_json_delta` pieces.
    inputs: Vec<String>,
    /// A Responses stream's final response.
    response: Option<Value>,
}

impl Gather {
    /// Nothing gathered yet, for a reply of `kind`.
    pub(super) const fn new(kind: Kind) -> Self {
        Self {
            kind,
            taken: 0,
            chat: String::new(),
            message: None,
            blocks: Vec::new(),
            inputs: Vec::new(),
            response: None,
        }
    }

    /// Takes one event's `data` and returns the text it adds to what the model writes,
    /// empty when it adds none.
    ///
    /// # Errors
    ///
    /// A stream past [`MAX_REPLY_BYTES`], a Messages or Responses event that is no JSON,
    /// out of order or missing its text, a tool input that is no JSON, and the stream's
    /// own `error` event.
    pub(super) fn event(&mut self, data: &str) -> Result<String, ModelError> {
        let framed = match self.kind {
            Kind::OpenAiChat if data.trim() != "[DONE]" => {
                data.len().saturating_add(CHAT_FRAMING_BYTES)
            }
            Kind::OpenAiChat | Kind::AnthropicMessages | Kind::OpenAiResponses => data.len(),
        };
        if !fits(self.taken, framed) {
            return Err(ModelError::Malformed(
                "the streamed reply passed its byte bound",
            ));
        }
        self.taken = self.taken.saturating_add(framed);
        match self.kind {
            Kind::OpenAiChat => Ok(self.chat_event(data)),
            Kind::AnthropicMessages => self.messages_event(&document(data)?, data),
            Kind::OpenAiResponses => self.responses_event(&document(data)?, data),
        }
    }

    /// The reply document the kind's parser reads.
    ///
    /// # Errors
    ///
    /// A Messages stream that sent no message, and a Responses stream that ended before
    /// its response did, which is a reply the model did not finish.
    pub(super) fn finish(self) -> Result<Vec<u8>, ModelError> {
        match self.kind {
            Kind::OpenAiChat => Ok(self.chat.into_bytes()),
            Kind::AnthropicMessages => {
                let mut message = self
                    .message
                    .ok_or(ModelError::Malformed("the stream carried no message"))?;
                message.insert(String::from("content"), Value::Array(self.blocks));
                Ok(Value::Object(message).to_string().into_bytes())
            }
            Kind::OpenAiResponses => {
                let response = self.response.ok_or_else(|| ModelError::Unfinished {
                    reason: String::from("absent"),
                })?;
                Ok(response.to_string().into_bytes())
            }
        }
    }

    /// A chat chunk, kept as one `data:` line. A chunk that is no JSON shows the person
    /// nothing and is judged by the chat parser at the end, which names its line.
    fn chat_event(&mut self, data: &str) -> String {
        if data.trim() == "[DONE]" {
            return String::new();
        }
        // A raw line break sits only between JSON tokens, where a space means the same.
        self.chat.push_str("data: ");
        self.chat.push_str(&data.replace(['\r', '\n'], " "));
        self.chat.push_str("\n\n");
        let Ok(chunk) = json::from_str::<Value>(data) else {
            return String::new();
        };
        let Some(delta) = chunk
            .get("choices")
            .and_then(|choices| choices.get(0_usize))
            .and_then(|choice| choice.get("delta"))
        else {
            return String::new();
        };
        // The text the model writes, then the arguments of each call it is writing: a
        // session that calls tools writes its command there (larry#508).
        let mut said = match delta.get("content").and_then(Value::as_str) {
            Some(text) => text.to_owned(),
            None => String::new(),
        };
        let arguments = delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|call| call.get("function")?.get("arguments")?.as_str());
        for piece in arguments {
            said.push_str(piece);
        }
        said
    }

    /// A Messages event.
    fn messages_event(&mut self, event: &Value, data: &str) -> Result<String, ModelError> {
        let index = event.get("index").and_then(Value::as_u64);
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                let message = event.get("message").and_then(Value::as_object).cloned();
                self.message =
                    Some(message.ok_or(ModelError::Malformed("message_start carries no message"))?);
            }
            Some("content_block_start") => {
                let block = event
                    .get("content_block")
                    .cloned()
                    .ok_or(ModelError::Malformed("a block starts with no block"))?;
                if index != u64::try_from(self.blocks.len()).ok() {
                    return Err(ModelError::Malformed("a block starts out of order"));
                }
                if self.blocks.len() >= MAX_MESSAGE_BLOCKS {
                    return Err(ModelError::Malformed(
                        "the stream declared too many content blocks",
                    ));
                }
                self.blocks.push(block);
                self.inputs.push(String::new());
            }
            Some("content_block_delta") => return self.delta(index, event.get("delta")),
            Some("content_block_stop") => self.stopped(index)?,
            Some("message_delta") => self.message_delta(event)?,
            Some("error") => {
                return Err(wire::status_error(STREAM_FAILED, None, data.as_bytes()));
            }
            _ => {}
        }
        Ok(String::new())
    }

    /// The block at `index`, with its input text.
    fn block(&mut self, index: Option<u64>) -> Result<(&mut Value, &mut String), ModelError> {
        let at = index
            .and_then(|index| usize::try_from(index).ok())
            .ok_or(ModelError::Malformed("a block event names no block"))?;
        match (self.blocks.get_mut(at), self.inputs.get_mut(at)) {
            (Some(block), Some(input)) => Ok((block, input)),
            _ => Err(ModelError::Malformed("a block event names no block")),
        }
    }

    /// A `content_block_delta`: text the model writes, or a piece of a tool's input, which
    /// the person sees as it is written too.
    fn delta(&mut self, index: Option<u64>, delta: Option<&Value>) -> Result<String, ModelError> {
        let (block, input) = self.block(index)?;
        let piece = |name: &str| {
            delta
                .and_then(|delta| delta.get(name))
                .and_then(Value::as_str)
                .ok_or(ModelError::Malformed("a block delta carries no text"))
        };
        match delta
            .and_then(|delta| delta.get("type"))
            .and_then(Value::as_str)
        {
            Some("text_delta") => {
                let text = piece("text")?;
                extend(block, "text", text);
                Ok(text.to_owned())
            }
            Some("thinking_delta") => {
                extend(block, "thinking", piece("thinking")?);
                Ok(String::new())
            }
            Some("signature_delta") => {
                extend(block, "signature", piece("signature")?);
                Ok(String::new())
            }
            Some("input_json_delta") => {
                let written = piece("partial_json")?;
                input.push_str(written);
                Ok(written.to_owned())
            }
            _ => Ok(String::new()),
        }
    }

    /// A `content_block_stop`: a tool block takes its whole input.
    fn stopped(&mut self, index: Option<u64>) -> Result<(), ModelError> {
        let (block, input) = self.block(index)?;
        let written = std::mem::take(input);
        if written.is_empty() {
            return Ok(());
        }
        let parsed =
            json::from_str::<Value>(&written).map_err(|cause| ModelError::StreamedInput {
                column: cause.column(),
            })?;
        if let Some(object) = block.as_object_mut() {
            object.insert(String::from("input"), parsed);
        }
        Ok(())
    }

    /// A `message_delta`: the stop reason and the usage counts it reports.
    fn message_delta(&mut self, event: &Value) -> Result<(), ModelError> {
        let message = self.message.as_mut().ok_or(ModelError::Malformed(
            "a message_delta came before its message",
        ))?;
        if let Some(delta) = event.get("delta").and_then(Value::as_object) {
            for name in ["stop_reason", "stop_sequence"] {
                if let Some(value) = delta.get(name) {
                    message.insert(name.to_owned(), value.clone());
                }
            }
        }
        if let Some(counts) = event.get("usage").and_then(Value::as_object) {
            match message.get_mut("usage").and_then(Value::as_object_mut) {
                Some(usage) => {
                    for (name, value) in counts {
                        usage.insert(name.to_owned(), value.clone());
                    }
                }
                None => {
                    message.insert(String::from("usage"), Value::Object(counts.clone()));
                }
            }
        }
        Ok(())
    }

    /// A Responses event.
    fn responses_event(&mut self, event: &Value, data: &str) -> Result<String, ModelError> {
        match event.get("type").and_then(Value::as_str) {
            Some("response.output_text.delta" | "response.function_call_arguments.delta") => event
                .get("delta")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or(ModelError::Malformed("a text delta carries no text")),
            Some("response.completed" | "response.incomplete" | "response.failed") => {
                let response = event
                    .get("response")
                    .cloned()
                    .ok_or(ModelError::Malformed("the final event carries no response"))?;
                self.response = Some(response);
                Ok(String::new())
            }
            Some("error") => Err(wire::status_error(STREAM_FAILED, None, data.as_bytes())),
            _ => Ok(String::new()),
        }
    }
}

/// One event's data read as JSON.
fn document(data: &str) -> Result<Value, ModelError> {
    json::from_str::<Value>(data).map_err(|cause| ModelError::NotJson {
        column: cause.column(),
    })
}

/// Appends `piece` to the text member `name` of `block`; a block with no such member yet
/// starts it.
fn extend(block: &mut Value, name: &str, piece: &str) {
    let Some(object) = block.as_object_mut() else {
        return;
    };
    let mut text = match object.get(name).and_then(Value::as_str) {
        Some(text) => text.to_owned(),
        None => String::new(),
    };
    text.push_str(piece);
    object.insert(name.to_owned(), json!(text));
}

#[cfg(test)]
#[path = "sim_stream.rs"]
mod sim;
