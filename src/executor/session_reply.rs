//! A terminal session's reply protocol: one step per turn, said as one JSON
//! object or as one call of a function tool (ADR 0185), parsed into the one
//! [`Reply`] and refused with an exact reason the model can retry from. This is
//! the wire half of a session — `super` runs the turn and seals the report,
//! while this module decides what a reply says (larry#93).

use std::collections::BTreeSet;
use std::fmt;

use lgwks_std::json::{self, Value, json};

use super::super::author::unfenced;
use super::super::compact::Said;
use super::super::edit::Edit;
use super::super::finish::Finish;
use super::super::patch::Patch;
use super::super::search::{Glob, Grep, Span};
use crate::model::{Called, Completion, MAX_CALLS, Tool, ToolCall};

/// Longest call id a session echoes back to the gateway, in bytes.
const MAX_CALL_ID_BYTES: usize = 128;

/// Longest tool name a batch echoes back to the gateway, in bytes: the bound
/// the Messages API puts on a `tool_use` name.
const MAX_TOOL_NAME_BYTES: usize = 64;

/// Each offered tool: its name, the reply key its call says, and the argument
/// member that holds that key's value, `None` when the arguments are the value.
const CALLS: [(&str, &str, Option<&str>); 9] = [
    ("shell", "command", Some("command")),
    ("read", "read", None),
    ("grep", "grep", None),
    ("glob", "glob", None),
    ("read_output", "read_output", None),
    ("edit", "edit", None),
    ("apply_patch", "patch", None),
    ("done", "done", Some("summary")),
    ("finish", "finish", None),
];

/// One reply, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reply {
    /// Run this command with `sh -c`.
    Command(String),
    /// The task is done; the summary for the person.
    Done(String),
    /// End the task on proof: a check that passed after the last change (larry#559).
    Finish(Finish),
    /// Show a numbered window of one file of the working directory with the
    /// whole file's digest (larry#948).
    Read {
        /// The repo-relative path to read.
        path: String,
        /// Which lines to show.
        span: Span,
    },
    /// Search the lines of the working directory's files (larry#948).
    Grep(Grep),
    /// List the working directory's files a glob matches (larry#948).
    Glob(Glob),
    /// Show a range of a command output the session kept whole under its ref (larry#272).
    ReadOutput {
        /// The ref the output's status line named.
        reference: String,
        /// The first byte of the range.
        offset: usize,
        /// The bytes asked for, at most the range bound.
        length: usize,
    },
    /// Apply one anchored edit to a file of the working directory.
    Edit(Edit),
    /// Apply a patch to files of the working directory, all or none.
    Patch(Patch),
}

/// Why a reply was refused; the model is told and may try again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReplyFault {
    /// The reply is over [`super::MAX_REPLY_BYTES`].
    TooLong,
    /// The reply, or its `apply_patch` arguments, is over
    /// [`super::MAX_PATCH_REPLY_BYTES`].
    PatchTooLong,
    /// The reply is not JSON; the parser's reason, so the model sees where it broke.
    NotJson(String),
    /// The reply is JSON but not an object.
    NotAnObject,
    /// The object does not hold exactly one key, `command`, `done`, `read`,
    /// `edit` or `patch`.
    Keys,
    /// The key's value, or an edit's or a patch's member, is not a string.
    NotAString,
    /// The command is empty or blank.
    EmptyCommand,
    /// The command, summary, path or edit text is over 4 KiB.
    FieldTooLong,
    /// The command, path, edit or patch text holds a NUL byte, which no shell
    /// argument, file name or text file can carry.
    Nul,
    /// The edit is not an object of `path`, `old`, `new` and `expect_digest`.
    EditShape,
    /// The patch is not an object of `text` and the `expect_digests` object.
    PatchShape,
    /// The `read_output` is not exactly a `ref` string and whole `offset` and `length`.
    ReadOutputShape,
    /// A `read`, `grep` or `glob` object holds a member it does not take, lacks
    /// one it needs, or holds one of the wrong type; the shape it takes.
    Shape(&'static str),
    /// The reply made more than [`MAX_CALLS`] calls.
    ManyCalls,
    /// The calls of one reply do not each have an id of their own and a tool
    /// name the history can carry.
    CallIds,
    /// The call lacks an id, a name or its arguments text, or its id is over
    /// [`MAX_CALL_ID_BYTES`].
    TornCall,
    /// The call named a tool the session does not offer.
    UnknownTool,
    /// The arguments are not an object holding the tool's one string member.
    Arguments,
}

impl fmt::Display for ReplyFault {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::TooLong => write!(out, "the reply is over {} bytes", super::MAX_REPLY_BYTES),
            Self::PatchTooLong => write!(
                out,
                "the reply is over {} bytes, the most a patch may be",
                super::MAX_PATCH_REPLY_BYTES
            ),
            Self::NotJson(ref cause) => write!(out, "the reply is not JSON ({cause})"),
            Self::NotAnObject => out.write_str("the reply is not a JSON object"),
            Self::Keys => out.write_str(
                "the object must hold exactly one key, command, done, finish, read, grep, glob, read_output, edit or patch",
            ),
            Self::Shape(shape) => write!(out, "the {shape}"),
            Self::NotAString => out.write_str("the value must be a string"),
            Self::EmptyCommand => out.write_str("the command is empty"),
            Self::FieldTooLong => write!(
                out,
                "the command, summary, path or edit text is over {} bytes",
                super::MAX_COMMAND_BYTES
            ),
            Self::Nul => out.write_str("the command, path, edit or patch text holds a NUL byte"),
            Self::EditShape => {
                out.write_str("the edit must hold exactly path, old, new and expect_digest")
            }
            Self::PatchShape => {
                out.write_str("the patch must hold exactly text and the expect_digests object")
            }
            Self::ReadOutputShape => out.write_str(
                "read_output must hold exactly ref, a string, and offset and length, whole numbers",
            ),
            Self::ManyCalls => {
                write!(out, "the reply made more than {MAX_CALLS} calls; none ran")
            }
            Self::CallIds => {
                out.write_str("the calls of one reply need distinct ids and tool names; none ran")
            }
            Self::TornCall => out.write_str("the call lacks an id, a name or its arguments text"),
            Self::UnknownTool => out
                .write_str("the tool is not shell, read, grep, glob, read_output, edit, apply_patch, done or finish"),
            Self::Arguments => {
                out.write_str("the arguments must be an object holding exactly the tool's member")
            }
        }
    }
}

/// A string no longer than one field may be.
fn bounded(field: &Value) -> Result<&str, ReplyFault> {
    let text = field.as_str().ok_or(ReplyFault::NotAString)?;
    if text.len() > super::MAX_COMMAND_BYTES {
        return Err(ReplyFault::FieldTooLong);
    }
    Ok(text)
}

/// Parses an `edit` value: exactly `path`, `old`, `new` and `expect_digest`,
/// each a bounded NUL-free string.
fn parse_edit(field: &Value) -> Result<Reply, ReplyFault> {
    let object = field
        .as_object()
        .filter(|object| object.len() == 4)
        .ok_or(ReplyFault::EditShape)?;
    let member = |key: &str| {
        let text = bounded(object.get(key).ok_or(ReplyFault::EditShape)?)?;
        if text.contains('\0') {
            return Err(ReplyFault::Nul);
        }
        Ok(text.to_owned())
    };
    Ok(Reply::Edit(Edit {
        path: member("path")?,
        old: member("old")?,
        new: member("new")?,
        expect_digest: member("expect_digest")?,
    }))
}

/// Parses a `patch` value: `text`, NUL-free and bounded by the reply alone, and
/// `expect_digests`, each changed file's path with its digest.
fn parse_patch(field: &Value) -> Result<Reply, ReplyFault> {
    let object = field
        .as_object()
        .filter(|object| object.len() == 2)
        .ok_or(ReplyFault::PatchShape)?;
    let text = object.get("text").ok_or(ReplyFault::PatchShape)?;
    let text = text.as_str().ok_or(ReplyFault::NotAString)?;
    if text.contains('\0') {
        return Err(ReplyFault::Nul);
    }
    let named = object
        .get("expect_digests")
        .and_then(Value::as_object)
        .ok_or(ReplyFault::PatchShape)?;
    let expect_digests = named
        .iter()
        .map(|(path, digest)| {
            let path: &str = path;
            let digest = digest.as_str().ok_or(ReplyFault::NotAString)?;
            Ok((path.to_owned(), digest.to_owned()))
        })
        .collect::<Result<_, ReplyFault>>()?;
    Ok(Reply::Patch(Patch {
        text: text.to_owned(),
        expect_digests,
    }))
}

/// Parses one model reply: one surrounding code fence and outer whitespace are
/// allowed. Past [`super::MAX_REPLY_BYTES`] only an object that says a patch is
/// read, up to [`super::MAX_PATCH_REPLY_BYTES`] (ADR 0219).
pub(crate) fn parse_reply(text: &str) -> Result<Reply, ReplyFault> {
    let body = unfenced(text).trim();
    let long = text.len() > super::MAX_REPLY_BYTES;
    if text.len() > super::MAX_PATCH_REPLY_BYTES {
        return Err(ReplyFault::PatchTooLong);
    }
    if long && !body.starts_with('{') {
        return Err(ReplyFault::TooLong);
    }
    let value: Value =
        json::from_str(body).map_err(|cause| ReplyFault::NotJson(cause.to_string()))?;
    let object = value.as_object().ok_or(ReplyFault::NotAnObject)?;
    let mut entries = object.iter();
    let (Some((key, field)), None) = (entries.next(), entries.next()) else {
        return Err(ReplyFault::Keys);
    };
    if long && key != "patch" {
        return Err(ReplyFault::TooLong);
    }
    step_of(key, field)
}

/// Parses a `read_output` value: a bounded `ref` string and whole `offset` and `length`.
fn parse_read_output(field: &Value) -> Result<Reply, ReplyFault> {
    let object = field
        .as_object()
        .filter(|object| object.len() == 3)
        .ok_or(ReplyFault::ReadOutputShape)?;
    let reference = bounded(object.get("ref").ok_or(ReplyFault::ReadOutputShape)?)?;
    let number = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|number| usize::try_from(number).ok())
            .ok_or(ReplyFault::ReadOutputShape)
    };
    Ok(Reply::ReadOutput {
        reference: reference.to_owned(),
        offset: number("offset")?,
        length: number("length")?,
    })
}

/// The `read`, `grep` and `glob` members (larry#948).
#[path = "session_reply_search.rs"]
mod search;
use self::search::{parse_finish, parse_glob, parse_grep, parse_read};

/// The step a reply's key and value, or a tool call's arguments, say.
fn step_of(name: &str, field: &Value) -> Result<Reply, ReplyFault> {
    match name {
        "edit" => return parse_edit(field),
        "read" => return parse_read(field),
        "grep" => return parse_grep(field),
        "glob" => return parse_glob(field),
        "finish" => return parse_finish(field),
        _ => {}
    }
    if name == "read_output" {
        return parse_read_output(field);
    }
    if name == "patch" {
        return parse_patch(field);
    }
    let text = bounded(field)?;
    match name {
        "command" if text.trim().is_empty() => Err(ReplyFault::EmptyCommand),
        "command" if text.contains('\0') => Err(ReplyFault::Nul),
        "command" => Ok(Reply::Command(text.to_owned())),
        "done" => Ok(Reply::Done(text.to_owned())),
        _ => Err(ReplyFault::Keys),
    }
}

/// What one completion asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Heard {
    /// One step, said in the reply's text or as its one call.
    Step(Reply),
    /// Several calls, in the reply's order.
    Batch(Vec<Member>),
}

/// One call of a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Member {
    /// The call as the conversation keeps it: a refused one holds no arguments,
    /// so the history never carries text the gateway cannot read back.
    pub(crate) call: ToolCall,
    /// The step it says, or why it is refused.
    pub(crate) step: Result<Reply, ReplyFault>,
}

/// What a completion says: the calls it made, else the JSON object in its
/// text, which a gateway that drops tools unread still answers with.
pub(crate) fn parse_heard(content: &str, called: &Called) -> Result<Heard, ReplyFault> {
    match *called {
        Called::One(ref call) => parse_call(call).map(Heard::Step),
        Called::Several(ref calls) => parse_batch(calls).map(Heard::Batch),
        Called::TooMany => Err(ReplyFault::ManyCalls),
        Called::Torn => Err(ReplyFault::TornCall),
        Called::Nothing => parse_reply(content).map(Heard::Step),
    }
}

/// Parses each call of a batch on its own. A batch whose calls cannot each be
/// echoed and answered under an id of their own is refused whole.
fn parse_batch(calls: &[ToolCall]) -> Result<Vec<Member>, ReplyFault> {
    let named = |name: &str| {
        (1..=MAX_TOOL_NAME_BYTES).contains(&name.len())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
    };
    let mut ids = BTreeSet::new();
    let fits = calls.iter().all(|call| {
        (1..=MAX_CALL_ID_BYTES).contains(&call.id.len())
            && named(&call.name)
            && ids.insert(call.id.as_str())
    });
    if !fits {
        return Err(ReplyFault::CallIds);
    }
    Ok(calls
        .iter()
        .map(|call| {
            let step = parse_call(call);
            let mut call = call.clone();
            if step.is_err() {
                call.arguments = String::from("{}");
            }
            Member { call, step }
        })
        .collect())
}

/// Parses one call into the step the JSON protocol would say, as [`CALLS`]
/// maps its arguments. An id that is empty or over its bound is a torn call.
fn parse_call(call: &ToolCall) -> Result<Reply, ReplyFault> {
    if !(1..=MAX_CALL_ID_BYTES).contains(&call.id.len()) {
        return Err(ReplyFault::TornCall);
    }
    let (bound, past) = if call.name == "apply_patch" {
        (super::MAX_PATCH_REPLY_BYTES, ReplyFault::PatchTooLong)
    } else {
        (super::MAX_REPLY_BYTES, ReplyFault::TooLong)
    };
    if call.arguments.len() > bound {
        return Err(past);
    }
    let &(_, key, member) = CALLS
        .iter()
        .find(|&&(name, ..)| name == call.name)
        .ok_or(ReplyFault::UnknownTool)?;
    let arguments: Value =
        json::from_str(&call.arguments).map_err(|cause| ReplyFault::NotJson(cause.to_string()))?;
    let field = match member {
        None => &arguments,
        Some(member) => arguments
            .as_object()
            .filter(|object| object.len() == 1)
            .and_then(|object| object.get(member))
            .ok_or(ReplyFault::Arguments)?,
    };
    step_of(key, field)
}

/// One function tool over the object `properties`: every member is required but one whose
/// description starts "Optional".
fn tool(name: &'static str, description: &'static str, properties: &Value) -> Tool {
    let required: Vec<Value> = properties
        .as_object()
        .into_iter()
        .flat_map(|members| members.iter())
        // A member whose description starts "Optional" is left out of `required`.
        .filter(|&(_, about)| {
            !about
                .get("description")
                .and_then(Value::as_str)
                .is_some_and(|about| about.starts_with("Optional"))
        })
        .map(|(member, _)| {
            let member: &str = member;
            json!(member)
        })
        .collect();
    Tool {
        name,
        description,
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

/// The function tools a session offers, one for each [`Reply`].
pub(crate) fn tools() -> Vec<Tool> {
    let text = |about: &str| json!({"type": "string", "description": about});
    let whole = |about: &str| json!({"type": "integer", "minimum": 0, "description": about});
    let signed = |about: &str| json!({"type": "integer", "description": about});
    let flag = |about: &str| json!({"type": "boolean", "description": about});
    vec![
        tool(
            "shell",
            "Run one command with sh -c in the working directory and see its exit status and output.",
            &json!({"command": text("The command, at most 4096 bytes.")}),
        ),
        tool(
            "read",
            "See numbered lines of one file of the working directory and the whole file's digest: up to 2000 lines or 16 KiB a read; the heading names the next offset when there is more.",
            &json!({
                "path": text("The repo-relative path."),
                "offset": signed("Optional: the first line, 1-based; negative counts from the end (-50 is the last 50 lines)."),
                "limit": json!({"type": "integer", "minimum": 1, "maximum": 2000, "description": "Optional: most lines, 1 to 2000."}),
            }),
        ),
        tool(
            "grep",
            "Search the lines of the working directory's files with a regex, skipping .git, .gitignore'd files, binaries and symlinks; matches sorted by path and line with exact totals.",
            &json!({
                "pattern": text("A regex (Rust syntax), matched against each line."),
                "path": text("Optional: a directory or file to search, repo-relative; the whole folder when absent."),
                "include": text("Optional: a glob each searched path must match, read beneath path, such as *.rs or lib/**/*.ts; one without / matches the file name."),
                "ignore_case": flag("Optional: match without regard to case."),
            }),
        ),
        tool(
            "glob",
            "List the working directory's files a glob matches, skipping .git, .gitignore'd files and symlinks; sorted by path with an exact total.",
            &json!({
                "pattern": text("A glob: * and ? stay within a name, ** crosses directories, [a-z] is a class; one without / matches the file name at any depth, one with / is read beneath path."),
                "path": text("Optional: a directory to search, repo-relative; the whole folder when absent."),
            }),
        ),
        tool(
            "read_output",
            "See a byte range of a command output that was cut; its status line names the ref.",
            &json!({"ref": text("The ref."), "offset": whole("The first byte."), "length": whole("Bytes, at most 8192.")}),
        ),
        tool(
            "edit",
            "Replace the one place old matches in a file. Refused when the digest is stale or the match is missing or ambiguous.",
            &json!({
                "path": text("The repo-relative path."),
                "old": text("Text in the file."),
                "new": text("Its replacement."),
                "expect_digest": text("The digest your last read or edit of the file showed."),
            }),
        ),
        tool(
            "apply_patch",
            "Change up to 16 files, all or none. The arguments are at most 32768 bytes.",
            &json!({
                "text": text("A patch from *** Begin Patch to *** End Patch with *** Add File: , *** Update File: (optional *** Move to: ) with @@ hunks, and *** Delete File: sections."),
                "expect_digests": {
                    "type": "object",
                    "description": "The digest of each file you update or delete, by path.",
                    "additionalProperties": {"type": "string"},
                },
            }),
        ),
        tool(
            "finish",
            "End the task on proof. Accepted only when your last command was exactly check, it exited 0, and no edit or patch came after it; the first call shows a checklist, and the same call again ends the task.",
            &json!({
                "summary": text("One line for the person."),
                "check": text("The exact command you ran last that proves the work: the tests, the build or the task's own check."),
                "artifacts": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Optional: repo-relative paths the task asks for; each must be a regular file.",
                },
            }),
        ),
        tool(
            "done",
            "End the task without proof; the report marks it unverified. Prefer finish.",
            &json!({"summary": text("One line for the person.")}),
        ),
    ]
}

/// The model reply as the conversation keeps it: the reply itself, or only its
/// length when it is past `bound`, so an oversized reply cannot grow the next
/// request. A blank reply is named, because the Messages API refuses an empty
/// turn.
fn kept_reply(reply: &str, bound: usize) -> String {
    if reply.trim().is_empty() {
        String::from("(an empty reply)")
    } else if reply.len() > bound {
        format!(
            "(a reply of {} bytes, over the bound, was dropped)",
            reply.len()
        )
    } else {
        reply.to_owned()
    }
}

/// What a completion says: the reply as the conversation keeps it and what it
/// parses into. Only calls that will each be answered are kept as calls; any
/// other reply is kept as text, so the next request never carries a call with
/// no result.
pub(crate) fn heard(completion: &Completion) -> (Said, Result<Heard, ReplyFault>) {
    let content = completion.content();
    let parsed = parse_heard(content, completion.called());
    let said = match *completion.called() {
        // A patch the session took is kept whole, so the model sees what it
        // changed (ADR 0219).
        Called::Nothing => {
            let bound = if matches!(parsed, Ok(Heard::Step(Reply::Patch(_)))) {
                super::MAX_PATCH_REPLY_BYTES
            } else {
                super::MAX_REPLY_BYTES
            };
            Said::Text(kept_reply(content, bound))
        }
        Called::One(ref call) if parsed.is_ok() => Said::Called(vec![call.clone()]),
        Called::One(ref call) => Said::Text(kept_reply(
            &format!("(called {} with {})", call.name, call.arguments),
            super::MAX_REPLY_BYTES,
        )),
        Called::Several(ref calls) => match parsed {
            Ok(Heard::Batch(ref members)) => {
                Said::Called(members.iter().map(|member| member.call.clone()).collect())
            }
            Ok(Heard::Step(_)) | Err(_) => {
                Said::Text(format!("({} calls in one reply)", calls.len()))
            }
        },
        Called::TooMany => Said::Text(String::from("(too many calls in one reply)")),
        Called::Torn => Said::Text(String::from("(an unreadable call)")),
    };
    (said, parsed)
}

#[cfg(test)]
mod tests {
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
}
