//! Fixed-case tests of the reply parser and its bounds: each reply shape parses, and a
//! reply at its bound is kept while one past it is refused (larry#716, ADR 0219).

use super::super::super::search::Span;
use super::super::{MAX_COMMAND_BYTES, MAX_PATCH_REPLY_BYTES, MAX_REPLY_BYTES};
use super::search::READ_SHAPE;
use super::{Edit, Heard, Patch, Reply, ReplyFault, kept_reply, parse_heard, parse_reply};
use crate::model::{Called, ToolCall};

/// Source: CWE-193, an off-by-one at a bound (larry#716, ADR 0219).
/// Requirement proved: a reply of exactly its bound is kept whole and one
/// byte past it is only counted.
#[test]
fn a_reply_is_kept_whole_up_to_its_bound_and_counted_past_it() {
    for bound in [MAX_REPLY_BYTES, MAX_PATCH_REPLY_BYTES] {
        let whole = "x".repeat(bound);
        assert_eq!(kept_reply(&whole, bound), whole, "at the bound");
        let past = "x".repeat(bound.saturating_add(1));
        assert_eq!(
            kept_reply(&past, bound),
            format!(
                "(a reply of {} bytes, over the bound, was dropped)",
                past.len()
            ),
            "one past the bound"
        );
    }
}

/// A `patch` object and `apply_patch` arguments of exactly `bytes` each.
fn patch_of(bytes: usize) -> (String, String) {
    let arguments = |length: usize| {
        let frame = "{\"text\":\"\",\"expect_digests\":{}}".len();
        let text = "p".repeat(length.saturating_sub(frame));
        format!("{{\"text\":\"{text}\",\"expect_digests\":{{}}}}")
    };
    let inner = arguments(bytes.saturating_sub("{\"patch\":}".len()));
    (format!("{{\"patch\":{inner}}}"), arguments(bytes))
}

/// Source: CWE-770 and the Messages `max_tokens` member (larry#716, ADR
/// 0219). Requirement proved: a patch, said as an object or as an
/// `apply_patch` call, is read up to 32,768 bytes and refused one byte past;
/// every other step keeps the 8,192 byte bound.
#[test]
fn a_patch_reply_reaches_its_own_bound_and_no_further() {
    let (object, arguments) = patch_of(MAX_PATCH_REPLY_BYTES);
    let (past_object, past_arguments) = patch_of(MAX_PATCH_REPLY_BYTES.saturating_add(1));
    assert_eq!(object.len(), MAX_PATCH_REPLY_BYTES, "exactly the bound");
    assert!(
        matches!(parse_reply(&object), Ok(Reply::Patch(_))),
        "an object at the bound"
    );
    assert_eq!(
        parse_reply(&past_object),
        Err(ReplyFault::PatchTooLong),
        "an object one past"
    );
    let torn = format!("{{\"patch\":{}", "p".repeat(MAX_REPLY_BYTES));
    assert!(
        matches!(parse_reply(&torn), Err(ReplyFault::NotJson(_))),
        "a long patch that is torn says why"
    );
    let padded = format!("{:<width$}", "{\"done\":\"z\"}", width = MAX_REPLY_BYTES);
    assert_eq!(
        parse_reply(&padded),
        Ok(Reply::Done(String::from("z"))),
        "another step of exactly the reply bound"
    );
    let long_done = format!("{{\"done\":\"{}\"}}", "z".repeat(MAX_REPLY_BYTES));
    assert_eq!(
        parse_reply(&long_done),
        Err(ReplyFault::TooLong),
        "no other step passes the reply bound"
    );

    let called = |name: &str, arguments: String| {
        let call = ToolCall {
            id: String::from("call-1"),
            name: String::from(name),
            arguments,
        };
        parse_heard("", &Called::One(call))
    };
    assert_eq!(arguments.len(), MAX_PATCH_REPLY_BYTES, "exactly the bound");
    assert!(
        matches!(
            called("apply_patch", arguments),
            Ok(Heard::Step(Reply::Patch(_)))
        ),
        "a call at the bound"
    );
    assert_eq!(
        called("apply_patch", past_arguments),
        Err(ReplyFault::PatchTooLong),
        "a call one past"
    );
    assert_eq!(
        called("shell", "x".repeat(MAX_REPLY_BYTES.saturating_add(1))),
        Err(ReplyFault::TooLong),
        "every other tool keeps the reply bound"
    );
}

/// A `patch` reply carries its text and digests, past the field bound; a
/// missing, extra, mistyped or NUL-carrying one is refused with the reason
/// the model retries from.
#[test]
fn a_patch_reply_parses_and_a_malformed_one_is_refused() {
    let reply = |body: &str| parse_reply(&format!("{{\"patch\":{body}}}"));
    let long = "x".repeat(MAX_COMMAND_BYTES.saturating_add(1));
    for text in ["*** Begin Patch", long.as_str()] {
        assert_eq!(
            reply(&format!(
                r#"{{"text":"{text}","expect_digests":{{"a.rs":"d"}}}}"#
            )),
            Ok(Reply::Patch(Patch {
                text: text.to_owned(),
                expect_digests: [(String::from("a.rs"), String::from("d"))].into(),
            })),
            "a well-formed patch parses"
        );
    }
    for shape in [
        r#""x""#,
        r#"{"text":"t"}"#,
        r#"{"text":"t","expect_digests":{},"more":"z"}"#,
        r#"{"text":"t","digests":{}}"#,
        r#"{"more":"t","expect_digests":{}}"#,
        r#"{"text":"t","expect_digests":[]}"#,
    ] {
        assert_eq!(reply(shape), Err(ReplyFault::PatchShape), "{shape}");
    }
    for mistyped in [
        r#"{"text":7,"expect_digests":{}}"#,
        r#"{"text":"t","expect_digests":{"a.rs":7}}"#,
    ] {
        assert_eq!(reply(mistyped), Err(ReplyFault::NotAString), "{mistyped}");
    }
    assert_eq!(
        reply(r#"{"text":"a\u0000","expect_digests":{}}"#),
        Err(ReplyFault::Nul),
        "a NUL in the text"
    );
}

/// A `command` field of exactly the bound parses; one byte past it is refused.
#[test]
fn a_command_field_at_the_bound_parses_and_one_past_is_refused() {
    let field = "x".repeat(MAX_COMMAND_BYTES);
    let reply = format!("{{\"command\":{field:?}}}");
    assert_eq!(
        parse_reply(&reply),
        Ok(Reply::Command(field)),
        "a field of exactly the bound parses"
    );
    let past = "x".repeat(MAX_COMMAND_BYTES.saturating_add(1));
    assert_eq!(
        parse_reply(&format!("{{\"command\":{past:?}}}")),
        Err(ReplyFault::FieldTooLong),
        "one byte past the bound is refused"
    );
}

/// A `read` reply carries its path, and optionally its window; a mistyped
/// one, an unknown member or a NUL is refused (larry#948).
#[test]
fn a_read_reply_parses_and_a_mistyped_one_is_refused() {
    assert_eq!(
        parse_reply("{\"read\":\"src/lib.rs\"}"),
        Ok(Reply::Read {
            path: String::from("src/lib.rs"),
            span: Span::WHOLE,
        }),
        "a read reply parses"
    );
    assert_eq!(
        parse_reply(r#"{"read":{"path":"a","offset":-20,"limit":5000}}"#),
        Ok(Reply::Read {
            path: String::from("a"),
            span: Span {
                offset: -20,
                limit: 2000
            },
        }),
        "a window parses and its limit is held to the bound"
    );
    for wrong in [
        r#"{"read":7}"#,
        r#"{"read":{"path":"a","lines":3}}"#,
        r#"{"read":{"offset":1}}"#,
        r#"{"read":{"path":"a","offset":"1"}}"#,
        r#"{"read":{"path":"a","limit":0}}"#,
    ] {
        assert_eq!(
            parse_reply(wrong),
            Err(ReplyFault::Shape(READ_SHAPE)),
            "{wrong}"
        );
    }
    assert_eq!(
        parse_reply("{\"read\":\"a\\u0000b\"}"),
        Err(ReplyFault::Nul),
        "a path holding a NUL is refused"
    );
}

/// An `edit` reply carries its four fields; a missing, extra, mistyped,
/// over-long or NUL-carrying one is refused with the reason the model
/// retries from.
#[test]
fn an_edit_reply_parses_and_a_malformed_one_is_refused() {
    let reply = |body: &str| parse_reply(&format!("{{\"edit\":{body}}}"));
    assert_eq!(
        reply(r#"{"path":"a.rs","old":"x","new":"y","expect_digest":"d"}"#),
        Ok(Reply::Edit(Edit {
            path: String::from("a.rs"),
            old: String::from("x"),
            new: String::from("y"),
            expect_digest: String::from("d"),
        })),
        "a well-formed edit parses"
    );
    for shape in [
        r#""x""#,
        r#"{"path":"a.rs","old":"x","new":"y"}"#,
        r#"{"path":"a.rs","old":"x","new":"y","expect_digest":"d","more":"z"}"#,
        r#"{"path":"a.rs","old":"x","new":"y","digest":"d"}"#,
    ] {
        assert_eq!(reply(shape), Err(ReplyFault::EditShape), "{shape}");
    }
    assert_eq!(
        reply(r#"{"path":"a.rs","old":7,"new":"y","expect_digest":"d"}"#),
        Err(ReplyFault::NotAString),
        "a mistyped member"
    );
    assert_eq!(
        reply(r#"{"path":"a.rs","old":"x","new":"a\u0000","expect_digest":"d"}"#),
        Err(ReplyFault::Nul),
        "a NUL in a member"
    );
    let long = "x".repeat(MAX_COMMAND_BYTES.saturating_add(1));
    assert_eq!(
        reply(&format!(
            r#"{{"path":"a.rs","old":"{long}","new":"y","expect_digest":"d"}}"#
        )),
        Err(ReplyFault::FieldTooLong),
        "a member past the bound"
    );
}

/// A reply of exactly the bound still reaches the parser; one byte past it never does.
#[test]
fn a_reply_at_the_bound_still_parses_and_one_past_is_refused() {
    let field = "x".repeat(MAX_REPLY_BYTES.saturating_sub(14));
    let reply = format!("{{\"command\":{field:?}}}");
    assert_eq!(
        reply.len(),
        MAX_REPLY_BYTES,
        "the reply is exactly the bound"
    );
    assert_eq!(
        parse_reply(&reply),
        Err(ReplyFault::FieldTooLong),
        "a reply of exactly the bound still parses"
    );
    assert_eq!(
        parse_reply(&format!("x{reply}")),
        Err(ReplyFault::TooLong),
        "one byte past the bound never parses"
    );
}
