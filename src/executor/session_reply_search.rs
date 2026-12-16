//! The `read`, `grep`, `glob` and `finish` members of a session reply (larry#948, ADR 0267,
//! larry#559, ADR 0268): a
//! bare string is the first member, an object holds only the members its tool takes,
//! and each is refused with the shape it takes, which the model retries from.

use lgwks_std::json::{Map, Value};

use super::super::super::author::MAX_PATH_BYTES;
use super::super::super::finish::{Finish, MAX_ARTIFACTS};
use super::super::super::search::{Glob, Grep, READ_LINES, Span};
use super::{Reply, ReplyFault, bounded};

/// The shape a `read` object takes.
pub(super) const READ_SHAPE: &str =
    "read must be a path, or an object of path and an optional integer offset and limit";
/// The shape a `grep` object takes.
pub(super) const GREP_SHAPE: &str =
    "grep must be an object of pattern and optional path, include and ignore_case";
/// The shape a `glob` object takes.
pub(super) const GLOB_SHAPE: &str =
    "glob must be a pattern, or an object of pattern and optional path";

/// The members of a `read`, `grep` or `glob` value: a bare string is its first
/// member, and an object may hold only the members `allowed` names.
fn members(field: &Value, allowed: &[&str], shape: &'static str) -> Result<Map, ReplyFault> {
    let mut object = Map::new();
    match *field {
        Value::String(_) => {
            let first = allowed.first().copied().ok_or(ReplyFault::Shape(shape))?;
            object.insert(first.to_owned(), field.clone());
        }
        Value::Object(ref given)
            if given.keys().all(|key| {
                let key: &str = key;
                allowed.contains(&key)
            }) =>
        {
            object.clone_from(given);
        }
        Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::Array(_)
        | Value::Object(_)
        | _ => return Err(ReplyFault::Shape(shape)),
    }
    Ok(object)
}

/// The bounded, NUL-free string member `key` of `object`; `None` when absent or
/// null and `optional`.
fn text_member(object: &Map, key: &str, shape: &'static str) -> Result<Option<String>, ReplyFault> {
    match object.get(key) {
        None | Some(&Value::Null) => Ok(None),
        Some(value @ &Value::String(_)) => {
            let text = bounded(value)?;
            if text.contains('\0') {
                return Err(ReplyFault::Nul);
            }
            Ok(Some(text.to_owned()))
        }
        Some(_) => Err(ReplyFault::Shape(shape)),
    }
}

/// Parses a `read` value: a path, or `path` with an optional `offset` (a whole
/// number, negative from the end) and `limit` (at most [`READ_LINES`]).
pub(super) fn parse_read(field: &Value) -> Result<Reply, ReplyFault> {
    let object = members(field, &["path", "offset", "limit"], READ_SHAPE)?;
    let path = text_member(&object, "path", READ_SHAPE)?.ok_or(ReplyFault::Shape(READ_SHAPE))?;
    let offset = match object.get("offset") {
        None | Some(&Value::Null) => 1,
        Some(value) => value.as_i64().ok_or(ReplyFault::Shape(READ_SHAPE))?,
    };
    let limit = match object.get("limit") {
        None | Some(&Value::Null) => READ_LINES,
        Some(value) => value
            .as_u64()
            .filter(|&limit| limit != 0)
            .and_then(|limit| usize::try_from(limit).ok())
            .ok_or(ReplyFault::Shape(READ_SHAPE))?
            .min(READ_LINES),
    };
    Ok(Reply::Read {
        path,
        span: Span { offset, limit },
    })
}

/// Parses a `grep` value: `pattern`, with an optional `path`, `include` glob and
/// `ignore_case`.
pub(super) fn parse_grep(field: &Value) -> Result<Reply, ReplyFault> {
    let object = members(
        field,
        &["pattern", "path", "include", "ignore_case"],
        GREP_SHAPE,
    )?;
    let pattern =
        text_member(&object, "pattern", GREP_SHAPE)?.ok_or(ReplyFault::Shape(GREP_SHAPE))?;
    let ignore_case = match object.get("ignore_case") {
        None | Some(&Value::Null) => false,
        Some(value) => value.as_bool().ok_or(ReplyFault::Shape(GREP_SHAPE))?,
    };
    Ok(Reply::Grep(Grep {
        pattern,
        path: root_or(text_member(&object, "path", GREP_SHAPE)?),
        include: text_member(&object, "include", GREP_SHAPE)?,
        ignore_case,
    }))
}

/// Parses a `glob` value: a pattern, or `pattern` with an optional `path`.
pub(super) fn parse_glob(field: &Value) -> Result<Reply, ReplyFault> {
    let object = members(field, &["pattern", "path"], GLOB_SHAPE)?;
    let pattern =
        text_member(&object, "pattern", GLOB_SHAPE)?.ok_or(ReplyFault::Shape(GLOB_SHAPE))?;
    Ok(Reply::Glob(Glob {
        pattern,
        path: root_or(text_member(&object, "path", GLOB_SHAPE)?),
    }))
}

/// The search path a reply named, or the workspace root, `.`, when it named none.
fn root_or(path: Option<String>) -> String {
    match path {
        Some(path) => path,
        None => String::from("."),
    }
}

/// The shape a `finish` object takes.
pub(super) const FINISH_SHAPE: &str =
    "finish must be an object of summary, check and optional artifacts, a list of at most 32 paths";

/// Parses a `finish` value: `summary`, the non-empty `check` command and optional
/// `artifacts`, each a bounded, NUL-free path (larry#559).
pub(super) fn parse_finish(field: &Value) -> Result<Reply, ReplyFault> {
    let object = members(field, &["summary", "check", "artifacts"], FINISH_SHAPE)?;
    let summary =
        text_member(&object, "summary", FINISH_SHAPE)?.ok_or(ReplyFault::Shape(FINISH_SHAPE))?;
    let check = text_member(&object, "check", FINISH_SHAPE)?
        .filter(|check| !check.trim().is_empty())
        .ok_or(ReplyFault::Shape(FINISH_SHAPE))?;
    let artifacts = match object.get("artifacts") {
        None | Some(&Value::Null) => Vec::new(),
        Some(value) => value
            .as_array()
            .filter(|paths| paths.len() <= MAX_ARTIFACTS)
            .ok_or(ReplyFault::Shape(FINISH_SHAPE))?
            .iter()
            .map(|path| match *path {
                Value::String(_) => {
                    let text = bounded(path)?;
                    if text.contains('\0') {
                        return Err(ReplyFault::Nul);
                    }
                    if text.len() > MAX_PATH_BYTES {
                        return Err(ReplyFault::Shape(FINISH_SHAPE));
                    }
                    Ok(text.to_owned())
                }
                Value::Null
                | Value::Bool(_)
                | Value::Number(_)
                | Value::Array(_)
                | Value::Object(_)
                | _ => Err(ReplyFault::Shape(FINISH_SHAPE)),
            })
            .collect::<Result<_, _>>()?,
    };
    Ok(Reply::Finish(Finish {
        summary,
        check,
        artifacts,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::super::super::finish::Finish;
    use super::super::super::super::search::{Glob, Grep};
    use super::super::{Reply, ReplyFault, parse_reply};
    use super::{FINISH_SHAPE, GLOB_SHAPE, GREP_SHAPE};

    /// A `finish` reply carries its summary, check and artifacts; a blank check, a
    /// bare string, a mistyped artifact or one list too long is refused by its shape.
    #[test]
    fn a_finish_reply_parses_and_a_malformed_one_is_refused() {
        assert_eq!(
            parse_reply(
                r#"{"finish":{"summary":"s","check":"cargo test","artifacts":["out.txt"]}}"#
            ),
            Ok(Reply::Finish(Finish {
                summary: String::from("s"),
                check: String::from("cargo test"),
                artifacts: vec![String::from("out.txt")],
            })),
        );
        let many = vec!["a"; 33];
        let long =
            lgwks_std::json::json!({"finish": {"summary": "s", "check": "c", "artifacts": many}});
        for wrong in [
            String::from(r#"{"finish":"done"}"#),
            String::from(r#"{"finish":{"summary":"s","check":"  "}}"#),
            String::from(r#"{"finish":{"summary":"s"}}"#),
            String::from(r#"{"finish":{"summary":"s","check":"c","artifacts":[1]}}"#),
            long.to_string(),
        ] {
            assert_eq!(
                parse_reply(&wrong),
                Err(ReplyFault::Shape(FINISH_SHAPE)),
                "{wrong}"
            );
        }
    }

    /// A `grep` and a `glob` reply carry their pattern and optional members; a
    /// missing pattern or an unknown member is refused by its shape (larry#948).
    #[test]
    fn a_search_reply_parses_and_a_malformed_one_is_refused() {
        assert_eq!(
            parse_reply(r#"{"grep":{"pattern":"fn main","include":"*.rs","ignore_case":true}}"#),
            Ok(Reply::Grep(Grep {
                pattern: String::from("fn main"),
                path: String::from("."),
                include: Some(String::from("*.rs")),
                ignore_case: true,
            })),
        );
        assert_eq!(
            parse_reply(r#"{"glob":"**/*.md"}"#),
            Ok(Reply::Glob(Glob {
                pattern: String::from("**/*.md"),
                path: String::from(".")
            })),
        );
        assert_eq!(
            parse_reply(r#"{"grep":{"path":"src"}}"#),
            Err(ReplyFault::Shape(GREP_SHAPE))
        );
        assert_eq!(
            parse_reply(r#"{"grep":{"pattern":"a","ignore_case":"yes"}}"#),
            Err(ReplyFault::Shape(GREP_SHAPE))
        );
        assert_eq!(
            parse_reply(r#"{"glob":{"pattern":"a","depth":2}}"#),
            Err(ReplyFault::Shape(GLOB_SHAPE))
        );
        assert_eq!(
            parse_reply(r#"{"glob":{"pattern":"a\u0000"}}"#),
            Err(ReplyFault::Nul)
        );
    }
}
