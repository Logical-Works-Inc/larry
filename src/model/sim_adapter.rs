//! Seeded simulations of the provider adapters (larry#205): every kind sends its own
//! body members and reads its own reply into the one `Usage` shape. One seed drives every
//! kind, temperature and count, so the same seeds replay the same verdicts.

use std::error::Error;

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::{ADAPTER_MAX_TOKENS, parse_completion, request_body, structured_content};
use crate::model::{Kind, Message, ModelError, Role, ToolCall, Usage};

/// What every test returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Seeds the simulations run.
const SEEDS: u64 = 256;

/// larry#753: the results of one reply's calls ride in one user turn on a
/// Messages request, in order, because the API refuses a result that is not in
/// the turn right after its call; a chat request keeps one `tool` message each.
#[test]
fn sim_the_results_of_one_reply_ride_in_one_turn() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let size = usize::try_from(rng.below(16)?)?.saturating_add(1);
        let ids: Vec<String> = (0..size).map(|at| format!("call-{seed}-{at}")).collect();
        let calls: Vec<ToolCall> = ids
            .iter()
            .map(|id| ToolCall {
                id: id.clone(),
                name: String::from("shell"),
                arguments: String::from("{}"),
            })
            .collect();
        let mut turns = vec![Message::new(Role::User, "do it"), Message::called(calls)];
        turns.extend(ids.iter().map(|id| Message::answered(id, id.as_str())));
        turns.push(Message::new(Role::Assistant, "done"));
        turns.push(Message::new(Role::User, "next"));

        let body = request_body(Kind::AnthropicMessages, "model-x", None, &turns);
        let sent: Value = lgwks_std::json::from_slice(&body)?;
        let results: Vec<Value> = ids
            .iter()
            .map(|id| json!({"type": "tool_result", "tool_use_id": id, "content": id}))
            .collect();
        let uses: Vec<Value> = ids
            .iter()
            .map(|id| json!({"type": "tool_use", "id": id, "name": "shell", "input": {}}))
            .collect();
        assert_eq!(
            sent.get("messages"),
            Some(&json!([
                {"role": "user", "content": "do it"},
                {"role": "assistant", "content": uses},
                {"role": "user", "content": results},
                {"role": "assistant", "content": "done"},
                {"role": "user", "content": "next"},
            ])),
            "seed {seed}: {size} results in one turn"
        );

        let body = request_body(Kind::OpenAiChat, "model-x", None, &turns);
        let sent: Value = lgwks_std::json::from_slice(&body)?;
        let chat = sent
            .get("messages")
            .and_then(Value::as_array)
            .ok_or("a messages list")?;
        assert_eq!(chat.len(), size.saturating_add(4), "seed {seed}: one each");
        let made: Vec<&str> = chat
            .get(1)
            .and_then(|turn| turn.get("tool_calls"))
            .and_then(Value::as_array)
            .ok_or("one turn of calls")?
            .iter()
            .filter_map(|call| call.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(made, ids, "seed {seed}: every call in order");
    }
    Ok(())
}

/// larry#205: every kind's body carries the model and its own members: chat
/// sends `messages`, responses sends `input`, messages sends `messages` plus
/// `system` and `max_tokens`; `temperature` rides only when the route pins it,
/// and a system turn never lands in a messages list. Catches an adapter that
/// sends one shape for every kind, or a temperature a model rejects.
#[test]
fn sim_each_kind_sends_its_own_members() -> TestResult {
    let turns = [
        Message::new(Role::System, "be terse"),
        Message::new(Role::User, "write it"),
        Message::new(Role::Assistant, "draft"),
    ];
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let temperature = match rng.below(2)? {
            0 => None,
            _ => Some(f64::from(u32::try_from(rng.below(9)?)?) / 4.0),
        };
        for kind in [
            Kind::OpenAiChat,
            Kind::AnthropicMessages,
            Kind::OpenAiResponses,
        ] {
            let body = request_body(kind, "model-x", temperature, &turns);
            let sent: Value = lgwks_std::json::from_slice(&body)?;
            assert_eq!(
                sent.get("model").and_then(Value::as_str),
                Some("model-x"),
                "seed {seed}: {kind:?} names the model"
            );
            match temperature {
                Some(degrees) => assert_eq!(
                    sent.get("temperature"),
                    Some(&json!(degrees)),
                    "seed {seed}: {kind:?} sends a pinned temperature"
                ),
                None => assert!(
                    sent.get("temperature").is_none(),
                    "seed {seed}: {kind:?} sends no temperature member"
                ),
            }
            assert!(
                sent.get("stream").is_none(),
                "seed {seed}: {kind:?} never streams"
            );
            match kind {
                Kind::OpenAiChat => {
                    let messages = sent
                        .get("messages")
                        .and_then(Value::as_array)
                        .ok_or("a messages list")?;
                    assert_eq!(messages.len(), 3, "seed {seed}: chat keeps every turn");
                    assert!(
                        sent.get("input").is_none() && sent.get("system").is_none(),
                        "seed {seed}: chat sends no input or system member"
                    );
                }
                Kind::AnthropicMessages => {
                    let messages = sent
                        .get("messages")
                        .and_then(Value::as_array)
                        .ok_or("a messages list")?;
                    assert_eq!(
                        messages.len(),
                        2,
                        "seed {seed}: the system turn rides as system, not in messages"
                    );
                    assert_eq!(
                        sent.get("system").and_then(Value::as_str),
                        Some("be terse"),
                        "seed {seed}: the system turn rides as system"
                    );
                    assert_eq!(
                        sent.get("max_tokens").and_then(Value::as_u64),
                        Some(u64::from(ADAPTER_MAX_TOKENS)),
                        "seed {seed}: max_tokens rides along"
                    );
                    assert!(
                        sent.get("input").is_none(),
                        "seed {seed}: messages sends no input member"
                    );
                }
                Kind::OpenAiResponses => {
                    assert!(
                        sent.get("messages").is_none() && sent.get("system").is_none(),
                        "seed {seed}: responses sends only input"
                    );
                    let input = sent
                        .get("input")
                        .and_then(Value::as_array)
                        .ok_or("an input list")?;
                    assert_eq!(input.len(), 3, "seed {seed}: responses keeps every turn");
                }
            }
        }
    }
    Ok(())
}

/// larry#205: each new kind reads its own reply into the one `Usage` shape: a
/// finished reply keeps its text and counts, and an impossible usage is
/// dropped. A structured file reply is its `content` string; anything else is
/// refused, never written. Catches a parser that knows only the chat envelope
/// or prices an impossible report.
#[test]
fn sim_each_new_kind_reads_its_reply_to_one_shape() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let prompt = rng.below(5000)?.saturating_add(10);
        let completion = rng.below(500)?;
        let cached = rng.below(prompt.saturating_add(1))?;
        let written = prompt.saturating_sub(cached);
        // larry#853: Anthropic's `input_tokens` is only what the cache neither served nor
        // took, so the whole prompt is that count and both cache counts.
        let fresh = rng.below(64)?;
        let want = Some(Usage {
            prompt_tokens: fresh.saturating_add(prompt),
            completion_tokens: completion,
            cached_tokens: Some(cached),
            cache_write_tokens: Some(written),
        });
        let anthropic = json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "tool_use", "id": "x", "name": "y", "input": {}},
            ],
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": fresh,
                "output_tokens": completion,
                "cache_read_input_tokens": cached,
                "cache_creation_input_tokens": written,
            },
        })
        .to_string();
        let reply = parse_completion(Kind::AnthropicMessages, anthropic.as_bytes())?;
        assert_eq!(
            reply.content(),
            "hello",
            "seed {seed}: only text blocks are content"
        );
        assert_eq!(
            reply.usage(),
            want,
            "seed {seed}: the counts land in one shape"
        );
        let responses = json!({
            "status": "completed",
            "output": [
                {"type": "reasoning", "summary": []},
                {"type": "message", "role": "assistant", "content": [
                    {"type": "output_text", "text": "hel"},
                    {"type": "refusal", "refusal": "no"},
                    {"type": "output_text", "text": "lo"},
                ]},
            ],
            "usage": {
                "input_tokens": prompt,
                "output_tokens": completion,
                "input_tokens_details": {"cached_tokens": cached},
            },
        })
        .to_string();
        let reply = parse_completion(Kind::OpenAiResponses, responses.as_bytes())?;
        assert_eq!(
            reply.content(),
            "hello",
            "seed {seed}: only output text is content"
        );
        assert_eq!(
            reply.usage(),
            Some(Usage {
                prompt_tokens: prompt,
                completion_tokens: completion,
                cached_tokens: Some(cached),
                cache_write_tokens: None,
            }),
            "seed {seed}: the cached input tokens land in one shape"
        );
        assert_eq!(
            structured_content(r#"{"content": "fn main() {}\n"}"#)?,
            "fn main() {}\n",
            "seed {seed}: a structured reply is its content string"
        );
        for bad in [r#"{"content": 7}"#, r#"{"other": "x"}"#] {
            assert!(
                matches!(structured_content(bad), Err(ModelError::Malformed(_))),
                "seed {seed}: {bad:?} is no structured reply"
            );
        }
        for bad in ["hi", "", r#"{"content": "ok""#] {
            assert!(
                matches!(structured_content(bad), Err(ModelError::NotJson { .. })),
                "seed {seed}: {bad:?} is no JSON document"
            );
        }
        assert_an_overflowing_prompt_is_no_report(completion, cached.saturating_add(1))?;
    }
    Ok(())
}

/// larry#853: counts that do not fit one prompt are no report, never a wrapped sum.
fn assert_an_overflowing_prompt_is_no_report(completion: u64, cached: u64) -> TestResult {
    let over = json!({
        "content": [{"type": "text", "text": "hello"}],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": u64::MAX,
            "output_tokens": completion,
            "cache_read_input_tokens": cached,
        },
    })
    .to_string();
    let reply = parse_completion(Kind::AnthropicMessages, over.as_bytes())?;
    assert_eq!(reply.usage(), None, "an overflow reports nothing: {cached}");
    Ok(())
}

/// larry#205: a reply the model did not finish is refused naming why, and a
/// reply with no content is malformed, on each new kind. Catches a parser that
/// reads a cut reply as a file.
#[test]
fn sim_each_new_kind_refuses_an_unfinished_or_torn_reply() {
    for (kind, cut) in [
        (
            Kind::AnthropicMessages,
            r#"{"content": [], "stop_reason": "max_tokens", "usage": {"input_tokens": 3, "output_tokens": 0}}"#,
        ),
        (
            Kind::OpenAiResponses,
            r#"{"status": "incomplete", "output": [], "usage": {"input_tokens": 3, "output_tokens": 0}}"#,
        ),
        // A request that offered no tool is never finished by a tool use (larry#713).
        (
            Kind::AnthropicMessages,
            r#"{"content": [{"type": "tool_use", "id": "x", "name": "y", "input": {}}], "stop_reason": "tool_use"}"#,
        ),
    ] {
        assert!(
            matches!(
                parse_completion(kind, cut.as_bytes()),
                Err(ModelError::Unfinished { .. })
            ),
            "{kind:?}: an unfinished reply is refused"
        );
    }
    for (kind, torn, why) in [
        (
            Kind::AnthropicMessages,
            r#"{"stop_reason": "end_turn", "usage": {"input_tokens": 3, "output_tokens": 0}}"#,
            "the reply names no content",
        ),
        (
            Kind::OpenAiResponses,
            r#"{"status": "completed", "usage": {"input_tokens": 3, "output_tokens": 0}}"#,
            "the reply names no output",
        ),
    ] {
        assert!(
            matches!(
                parse_completion(kind, torn.as_bytes()),
                Err(ModelError::Malformed(_))
            ),
            "{kind:?}: {why}"
        );
    }
    for (kind, raw) in [
        (Kind::AnthropicMessages, "not json"),
        (Kind::OpenAiResponses, "not json"),
    ] {
        assert!(
            matches!(
                parse_completion(kind, raw.as_bytes()),
                Err(ModelError::NotJson { .. })
            ),
            "{kind:?}: a reply that is not JSON is refused as itself"
        );
    }
}
