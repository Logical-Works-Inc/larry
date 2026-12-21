//! The streamed reply assembler (larry#508, ADR 0239): for every seed, a reply cut into
//! seeded pieces and streamed in each kind's events gathers to the document the kind's
//! parser reads as the same completion, and the drafts it hands back are the reply's text
//! in order; a stream past its bound, out of order or failing mid-way is refused typed; the
//! streamed body names each kind's cache hints. Sources: the OpenAI chat-completions and
//! Responses streaming events, the Anthropic Messages streaming events and prompt-caching
//! breakpoints, CWE-770 (every bound holds).

use lgwks_std::json::{self, Map, Value, json};
use lgwks_std::seeded::Seeded;

use super::super::route::Kind;
use super::super::{MAX_REPLY_BYTES, ModelError, wire};
use super::{CHAT_FRAMING_BYTES, Gather, MAX_MESSAGE_BLOCKS, cache_key, fits, heard};

/// What a sim returns.
type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// The three kinds every sim covers.
const KINDS: [Kind; 3] = [
    Kind::OpenAiChat,
    Kind::AnthropicMessages,
    Kind::OpenAiResponses,
];

/// `text` cut into pieces of one to eight characters, each width read from `widths`.
fn pieces(widths: &[u8], text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut cut = Vec::new();
    let mut at = 0_usize;
    for width in widths.iter().cycle() {
        if at >= chars.len() {
            break;
        }
        let take = usize::from(width % 8).saturating_add(1);
        cut.push(chars.iter().skip(at).take(take).collect());
        at = at.saturating_add(take);
    }
    cut
}

/// The events of a finished reply of `kind` whose text arrives as `cut`.
fn events(kind: Kind, cut: &[String]) -> Vec<Value> {
    let text: String = cut.concat();
    match kind {
        Kind::OpenAiChat => {
            let mut all: Vec<Value> = cut
                .iter()
                .map(|piece| json!({"choices": [{"index": 0, "delta": {"content": piece}}]}))
                .collect();
            all.push(
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 7, "completion_tokens": 3}}),
            );
            all
        }
        Kind::AnthropicMessages => {
            let mut all = vec![
                json!({"type": "message_start", "message": {"type": "message", "role": "assistant",
                    "content": [], "usage": {"input_tokens": 7, "output_tokens": 1}}}),
                json!({"type": "content_block_start", "index": 0,
                       "content_block": {"type": "text", "text": ""}}),
            ];
            all.extend(cut.iter().map(|piece| {
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": piece}})
            }));
            all.push(json!({"type": "content_block_stop", "index": 0}));
            all.push(
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                            "usage": {"output_tokens": 3}}),
            );
            all.push(json!({"type": "message_stop"}));
            all
        }
        Kind::OpenAiResponses => {
            let mut all: Vec<Value> = cut
                .iter()
                .map(|piece| json!({"type": "response.output_text.delta", "delta": piece}))
                .collect();
            all.push(
                json!({"type": "response.completed", "response": {"status": "completed",
                "output": [{"type": "message", "content": [{"type": "output_text", "text": text}]}],
                "usage": {"input_tokens": 7, "output_tokens": 3}}}),
            );
            all
        }
    }
}

/// `events` gathered: the drafts handed back and the finished document.
fn gathered(kind: Kind, events: &[Value]) -> Result<(String, Vec<u8>), ModelError> {
    let mut gather = Gather::new(kind);
    let mut drafts = String::new();
    for event in events {
        drafts.push_str(&gather.event(&event.to_string())?);
    }
    Ok((drafts, gather.finish()?))
}

/// For every seed and kind, a reply streamed in seeded pieces gathers to the completion its
/// parser reads, with the same text, usage and nothing called, and the drafts are its text.
#[test]
fn sim_each_kind_gathers_to_the_document_its_parser_reads() -> TestResult {
    for seed in 0..256_u64 {
        let mut rng = Seeded::from_seed(seed);
        let text = format!(
            "reply {} — naïve {}\n",
            rng.below(1_000_000)?,
            rng.below(97)?
        );
        let widths = (0..16)
            .map(|_| rng.below(8).map(|width| width.to_le_bytes()[0]))
            .collect::<Result<Vec<u8>, _>>()?;
        let cut = pieces(&widths, &text);
        for kind in KINDS {
            let (drafts, document) = gathered(kind, &events(kind, &cut))?;
            assert_eq!(
                drafts, text,
                "seed {seed} {kind:?}: the drafts are the reply"
            );
            let completion = wire::parse_completion(kind, &document)?;
            assert_eq!(completion.content, text, "seed {seed} {kind:?}");
            let usage = completion.usage().ok_or("the usage is kept")?;
            assert_eq!(
                (usage.prompt_tokens, usage.completion_tokens),
                (7, 3),
                "{kind:?}"
            );
        }
    }
    Ok(())
}

/// For every seed and kind, a call's arguments streamed in two seeded pieces are drafted as
/// they land, whole and in order: a session that calls tools writes its command there.
#[test]
fn sim_a_calls_arguments_are_drafted_as_they_are_written() -> TestResult {
    for seed in 0..64_u64 {
        let mut rng = Seeded::from_seed(seed);
        let arguments = json!({"command": format!("echo step {}", rng.below(1_000)?)}).to_string();
        let cut = usize::try_from(rng.below(u64::try_from(arguments.len())?)?)?;
        let (head, tail) = arguments.split_at(cut);
        let events = [
            (
                Kind::OpenAiChat,
                vec![
                    json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0,
                        "id": "call_0", "type": "function",
                        "function": {"name": "shell", "arguments": head}}]}}]}),
                    json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0,
                        "function": {"arguments": tail}}]}}]}),
                ],
            ),
            (
                Kind::AnthropicMessages,
                vec![
                    json!({"type": "message_start", "message": {"role": "assistant", "content": []}}),
                    json!({"type": "content_block_start", "index": 0, "content_block":
                        {"type": "tool_use", "id": "toolu_0", "name": "shell", "input": {}}}),
                    json!({"type": "content_block_delta", "index": 0,
                        "delta": {"type": "input_json_delta", "partial_json": head}}),
                    json!({"type": "content_block_delta", "index": 0,
                        "delta": {"type": "input_json_delta", "partial_json": tail}}),
                    json!({"type": "content_block_stop", "index": 0}),
                ],
            ),
            (
                Kind::OpenAiResponses,
                vec![
                    json!({"type": "response.function_call_arguments.delta", "delta": head}),
                    json!({"type": "response.function_call_arguments.delta", "delta": tail}),
                ],
            ),
        ];
        for (kind, stream) in events {
            let mut gather = Gather::new(kind);
            let mut drafts = String::new();
            for event in &stream {
                drafts.push_str(&gather.event(&event.to_string())?);
            }
            assert_eq!(drafts, arguments, "seed {seed} {kind:?}");
        }
    }
    Ok(())
}

/// The reply bound holds to the byte on both paths (CWE-193, an off-by-one at a bound): a
/// reply of exactly [`MAX_REPLY_BYTES`] fits, one byte more does not, whether it is held
/// whole or gathered from events; a chat stream asks for its usage by value.
#[test]
fn sim_a_reply_fits_its_bound_to_the_byte() -> TestResult {
    for seed in 0..64_u64 {
        let mut rng = Seeded::from_seed(seed);
        let held = usize::try_from(rng.below(u64::try_from(MAX_REPLY_BYTES)?)?)?;
        let room = MAX_REPLY_BYTES.saturating_sub(held);
        assert!(fits(held, room), "seed {seed}: exactly the bound fits");
        assert!(!fits(held, room.saturating_add(1)), "seed {seed}: one past");
    }
    let mut gather = Gather::new(Kind::OpenAiChat);
    let pad = "x".repeat(MAX_REPLY_BYTES.saturating_sub(CHAT_FRAMING_BYTES));
    assert_eq!(
        gather.event(&pad),
        Ok(String::new()),
        "a chat stream of the bound"
    );
    let bound = ModelError::Malformed("the streamed reply passed its byte bound");
    assert_eq!(gather.event("x"), Err(bound), "one byte past it");
    let body: Value = json::from_slice(&heard(Kind::OpenAiChat, Map::new(), "k"))?;
    assert_eq!(
        body.get("stream_options"),
        Some(&json!({"include_usage": true})),
        "a chat stream asks for its usage"
    );
    Ok(())
}

/// One-byte chat events pay their eight framing bytes, so the stored wire text cannot grow
/// past [`MAX_REPLY_BYTES`] with amplification (larry#961).
#[test]
fn sim_chat_framing_is_charged_against_the_reply_bound() {
    let mut gather = Gather::new(Kind::OpenAiChat);
    let per_event = CHAT_FRAMING_BYTES.saturating_add(1);
    let expected = MAX_REPLY_BYTES.div_euclid(per_event);
    let mut accepted = 0_usize;
    loop {
        match gather.event("x") {
            Ok(_) => accepted = accepted.saturating_add(1),
            Err(cause) => {
                assert_eq!(
                    cause,
                    ModelError::Malformed("the streamed reply passed its byte bound")
                );
                break;
            }
        }
        assert!(
            accepted <= expected.saturating_add(1),
            "framing bytes are charged"
        );
    }
    assert_eq!(accepted, expected, "the bound counts every framing byte");
    assert!(gather.chat.len() <= MAX_REPLY_BYTES);
}

/// Messages blocks are capped explicitly and a block past the cap is refused typed (larry#961).
#[test]
fn sim_messages_blocks_are_capped_typed() -> TestResult {
    let mut gather = Gather::new(Kind::AnthropicMessages);
    for index in 0..MAX_MESSAGE_BLOCKS {
        let event = json!({
            "type": "content_block_start",
            "index": u64::try_from(index)?,
            "content_block": {"type": "text", "text": ""}
        });
        assert_eq!(gather.event(&event.to_string())?, String::new());
    }
    let past = json!({
        "type": "content_block_start",
        "index": u64::try_from(MAX_MESSAGE_BLOCKS)?,
        "content_block": {"type": "text", "text": ""}
    });
    assert_eq!(
        gather.event(&past.to_string()),
        Err(ModelError::Malformed(
            "the stream declared too many content blocks"
        ))
    );
    Ok(())
}

/// A stopped tool block parses and then releases its raw JSON buffer (larry#961).
#[test]
fn sim_stopped_tool_input_drains_the_raw_buffer() -> TestResult {
    let mut gather = Gather::new(Kind::AnthropicMessages);
    gather.event(
        &json!({"type": "message_start", "message": {"id": "m", "role": "assistant"}}).to_string(),
    )?;
    gather.event(
        &json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "tool_use", "id": "t", "name": "read", "input": {}}})
        .to_string(),
    )?;
    gather.event(
        &json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "input_json_delta", "partial_json": "{\"path\":\"a\"}"}})
        .to_string(),
    )?;
    gather.event(&json!({"type": "content_block_stop", "index": 0}).to_string())?;
    assert!(
        gather.inputs.first().is_some_and(String::is_empty),
        "the raw input is drained"
    );
    assert_eq!(
        gather.inputs.first().map(String::capacity),
        Some(0),
        "the drained input releases its buffer"
    );
    assert_eq!(
        gather.blocks.first().and_then(|block| block.get("input")),
        Some(&json!({"path": "a"})),
        "the parsed input stays on the block"
    );
    Ok(())
}

/// A message_delta cannot overwrite the message identity or content (larry#961).
#[test]
fn sim_message_delta_keeps_only_stop_fields() -> TestResult {
    let mut gather = Gather::new(Kind::AnthropicMessages);
    gather.event(
        &json!({"type": "message_start",
                "message": {"id": "m1", "role": "assistant", "content": []}})
        .to_string(),
    )?;
    gather.event(
        &json!({"type": "message_delta",
                "delta": {"stop_reason": "max_tokens", "stop_sequence": "END",
                          "id": "evil", "role": "evil", "content": [{"type": "text", "text": "x"}]}})
        .to_string(),
    )?;
    let body: Value = json::from_slice(&gather.finish()?)?;
    assert_eq!(body.get("id"), Some(&json!("m1")));
    assert_eq!(body.get("role"), Some(&json!("assistant")));
    assert_eq!(body.get("stop_reason"), Some(&json!("max_tokens")));
    assert_eq!(body.get("stop_sequence"), Some(&json!("END")));
    assert_eq!(body.get("content"), Some(&json!([])));
    Ok(())
}

/// An extended-thinking block keeps its signature delta (larry#961).
#[test]
fn sim_thinking_signature_delta_is_kept() -> TestResult {
    let mut gather = Gather::new(Kind::AnthropicMessages);
    gather.event(
        &json!({"type": "message_start", "message": {"id": "m", "role": "assistant"}}).to_string(),
    )?;
    gather.event(
        &json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "thinking", "thinking": ""}})
        .to_string(),
    )?;
    gather.event(
        &json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "thinking_delta", "thinking": "plan"}})
        .to_string(),
    )?;
    gather.event(
        &json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "signature_delta", "signature": "sig-1"}})
        .to_string(),
    )?;
    let body: Value = json::from_slice(&gather.finish()?)?;
    let block = body
        .get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| blocks.first());
    assert_eq!(
        block.and_then(|block| block.get("thinking")),
        Some(&json!("plan"))
    );
    assert_eq!(
        block.and_then(|block| block.get("signature")),
        Some(&json!("sig-1"))
    );
    Ok(())
}

/// A stream past the reply bound, a block out of order, a delta with no text, an error
/// event and a stream that ends unfinished are each refused typed.
#[test]
fn sim_every_broken_stream_is_refused_typed() {
    for kind in KINDS {
        let mut gather = Gather::new(kind);
        let big = "x".repeat(MAX_REPLY_BYTES.div_euclid(4));
        let mut refused = None;
        for _ in 0..5 {
            if let Err(cause) = gather.event(&json!({"type": "ping", "pad": big}).to_string()) {
                refused = Some(cause);
                break;
            }
        }
        let bound = ModelError::Malformed("the streamed reply passed its byte bound");
        assert_eq!(refused, Some(bound), "{kind:?}");
    }
    let messages = [
        (
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text"}}),
            ModelError::Malformed("a block starts out of order"),
        ),
        (
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta"}}),
            ModelError::Malformed("a block event names no block"),
        ),
        (
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}}),
            ModelError::Malformed("a message_delta came before its message"),
        ),
    ];
    for (event, want) in messages {
        let mut gather = Gather::new(Kind::AnthropicMessages);
        assert_eq!(gather.event(&event.to_string()), Err(want));
    }
    let failure =
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}});
    for kind in [Kind::AnthropicMessages, Kind::OpenAiResponses] {
        let refused = Gather::new(kind).event(&failure.to_string());
        assert!(
            matches!(refused, Err(ModelError::Server { status: 502, ref detail }) if detail.contains("busy")),
            "{kind:?}: {refused:?}"
        );
    }
    let unfinished = Gather::new(Kind::OpenAiResponses).finish();
    let absent = ModelError::Unfinished {
        reason: String::from("absent"),
    };
    assert_eq!(unfinished, Err(absent));
    let no_message = Gather::new(Kind::AnthropicMessages).finish();
    assert_eq!(
        no_message,
        Err(ModelError::Malformed("the stream carried no message"))
    );
}

/// A streamed body asks to stream and names its kind's cache hints: one key a tenant and
/// route, never another tenant's, and on Messages the system block, the last tool and the
/// newest turn's last block.
#[test]
fn sim_a_streamed_body_names_its_cache_hints() -> TestResult {
    let key = cache_key("tenant-a", "route-1");
    assert_eq!(key, cache_key("tenant-a", "route-1"));
    assert_ne!(key, cache_key("tenant-b", "route-1"));
    assert_ne!(key, cache_key("tenant-a", "route-2"));
    assert_eq!(key.len(), 32);
    for kind in [Kind::OpenAiChat, Kind::OpenAiResponses] {
        let body: Value = json::from_slice(&heard(kind, Map::new(), &key))?;
        assert_eq!(body.get("stream"), Some(&json!(true)));
        assert_eq!(body.get("prompt_cache_key"), Some(&json!(key)));
        let usage = body
            .get("stream_options")
            .and_then(|options| options.get("include_usage"));
        assert_eq!(usage.is_some(), kind == Kind::OpenAiChat, "{kind:?}");
    }
    let mut object = Map::new();
    object.insert(String::from("system"), json!("rules"));
    object.insert(String::from("tools"), json!([{"name": "a"}, {"name": "b"}]));
    object.insert(String::from("messages"), json!([
        {"role": "user", "content": "task"},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "1", "content": "x"},
                                     {"type": "tool_result", "tool_use_id": "2", "content": "y"}]},
    ]));
    let body: Value = json::from_slice(&heard(Kind::AnthropicMessages, object, &key))?;
    let mark = json!({"type": "ephemeral"});
    assert_eq!(
        body.get("prompt_cache_key"),
        None,
        "Messages takes breakpoints, not a key"
    );
    assert_eq!(
        body.get("system"),
        Some(&json!([{"type": "text", "text": "rules", "cache_control": mark}]))
    );
    let tools = body.get("tools").and_then(Value::as_array).ok_or("tools")?;
    assert_eq!(
        tools.first().and_then(|tool| tool.get("cache_control")),
        None
    );
    assert_eq!(
        tools.last().and_then(|tool| tool.get("cache_control")),
        Some(&mark)
    );
    let turns = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("turns")?;
    assert_eq!(
        turns.first().and_then(|turn| turn.get("content")),
        Some(&json!("task"))
    );
    let last = turns
        .last()
        .and_then(|turn| turn.get("content"))
        .and_then(Value::as_array)
        .ok_or("blocks")?;
    assert_eq!(
        last.first().and_then(|block| block.get("cache_control")),
        None
    );
    assert_eq!(
        last.last().and_then(|block| block.get("cache_control")),
        Some(&mark)
    );
    Ok(())
}
