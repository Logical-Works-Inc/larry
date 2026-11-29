//! MCP server over stdio, started by `larry mcp`.
//!
//! Written from the Model Context Protocol specification, revision 2026-07-28
//! (stateless: every request names its version and client capabilities in
//! `_meta`, `server/discover`, `resultType`, cache hints) and, for clients that
//! open with `initialize`, the initialize lifecycle of 2025-11-25, 2025-06-18,
//! 2025-03-26 and 2024-11-05. A dual-era server picks the era from how the
//! client opens (2026-07-28 Versioning): an `initialize` request selects legacy
//! semantics for this process, a request carrying the per-request version in
//! `_meta` is served statelessly, in either order, on the same process. The
//! forge-mcp copy this replaces is not the reference: its Codex-adapted client
//! framing is not ported.
//!
//! Bounds: a frame over `wire::MAX_FRAME_BYTES` (1 MiB) is discarded as it
//! streams in and answered with `-32600`; the server keeps serving. The reader
//! holds one frame at a time and answers it at once, except a task run, which
//! goes to a bounded set of runners (`tasks`, ADR 0165): at most 20 are held,
//! one past that is `task_overloaded`, `notifications/cancelled` stops one and
//! end of input stops them all, then ends the loop with exit code 0.

mod legacy;
mod modern;
mod tasks;
mod tools;
pub(crate) mod wire;

use crate::faults::Faults;
use lgwks_std::json::{Map, Value, json};
use std::io::{self, BufRead, Write};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use tasks::{Admission, Era, Job, Outbox, Submission};

/// The stateless revision: newest, served per request.
const MODERN_VERSION: &str = "2026-07-28";
/// The newest legacy revision: the reply to an `initialize` that names one not served.
const LATEST_LEGACY: &str = "2025-11-25";
/// Legacy revisions served through `initialize`, newest first.
const LEGACY_VERSIONS: [&str; 4] = [LATEST_LEGACY, "2025-06-18", "2025-03-26", "2024-11-05"];
/// Guidance for the model, in `initialize` and `server/discover` results.
const INSTRUCTIONS: &str = "Hand Larry a typed task with larry_submit_task.";

/// Every revision this process serves, newest first, as `server/discover` and
/// `UnsupportedProtocolVersionError` advertise them.
fn supported_versions() -> Vec<&'static str> {
    let mut versions = vec![MODERN_VERSION];
    versions.extend(LEGACY_VERSIONS);
    versions
}

/// Who answers: the `serverInfo` of `initialize` and of every stateless result.
fn identity() -> Value {
    json!({ "name": "larry", "title": "Larry", "version": env!("CARGO_PKG_VERSION") })
}

/// What the server offers; the tool set is static, so nothing ever changes.
fn capabilities() -> Value {
    json!({ "tools": { "listChanged": false } })
}

/// Serves MCP until the reader reaches end of input. The executor behind
/// `larry_submit_task` is read from the environment once, as the process starts.
///
/// # Errors
///
/// The reader or the writer failed; a malformed or oversized frame is answered, never an error.
pub fn serve<R: BufRead, W: Write + Send>(reader: R, writer: W) -> io::Result<()> {
    // A variable Larry reads that is not UTF-8 refuses the snapshot: the server
    // then runs with no executor and says why, never on a default it fell back to.
    let executor = match crate::executor::process_env() {
        Ok(read) => tools::Executor::from_env(read),
        // The typed refusal names the variable; every tool call answers it (larry#343).
        Err(error) => tools::Executor::Absent(error),
    };
    serve_bounded(reader, writer, wire::MAX_FRAME_BYTES, &executor)
}

/// `serve` with an explicit frame bound and executor, so a unit test can use small ones.
fn serve_bounded<R: BufRead, W: Write + Send>(
    reader: R,
    writer: W,
    max: usize,
    executor: &tools::Executor,
) -> io::Result<()> {
    serve_with(reader, writer, max, executor, &tools::run)
}

/// `serve_bounded` with the run behind each task named, so a simulation can hold
/// one. The scope owns every runner and joins it before this returns.
fn serve_with<R: BufRead, W: Write + Send, F: tasks::TaskRun>(
    reader: R,
    writer: W,
    max: usize,
    executor: &tools::Executor,
    run: &F,
) -> io::Result<()> {
    // A server with no executor has no state directory to name (larry#515).
    let faults = match *executor {
        tools::Executor::Connected(ref settings) => settings.faults().clone(),
        tools::Executor::Absent(_) => Faults::operator(None),
    };
    let outbox = Outbox::new(writer, faults);
    let (queue, receiver) = sync_channel(tasks::MAX_HELD);
    let waiting = tasks::Waiting::new(receiver, run);
    let read = std::thread::scope(|runners| {
        // Moved in, so every way out of this scope ends the runners' queue.
        let queue = queue;
        for _ in 0..tasks::RUNNERS {
            std::thread::Builder::new()
                .name(String::from("mcp-task"))
                .spawn_scoped(runners, || tasks::work(&waiting, &outbox))?;
        }
        let read = read_frames(reader, max, executor, &outbox, &queue);
        // The client is gone, or its stream is: nothing keeps running for it.
        outbox.cancel_all();
        read
    });
    read.and(outbox.close())
}

/// Reads frames until end of input or a write fault: each is answered at once,
/// except a task run, which is queued.
fn read_frames<'run, R: BufRead, W: Write>(
    mut reader: R,
    max: usize,
    executor: &'run tools::Executor,
    outbox: &Outbox<W>,
    queue: &SyncSender<Job<'run>>,
) -> io::Result<()> {
    let mut session = Session {
        lifecycle: legacy::Lifecycle::default(),
        executor,
    };
    while !outbox.broken() {
        let step = match wire::read_frame(&mut reader, max)? {
            wire::Frame::End => break,
            wire::Frame::Oversized => Step::Reply(wire::error(
                &Value::Null,
                wire::INVALID_REQUEST,
                "frame exceeds the size limit and was discarded",
            )),
            wire::Frame::Line(bytes) => session.handle(&bytes),
        };
        match step {
            Step::Silent => {}
            Step::Reply(reply) => outbox.send(&reply),
            Step::Cancel(id) => outbox.cancel(&id),
            Step::Run(submission) => hold(submission, outbox, queue),
        }
    }
    Ok(())
}

/// Queues one task run, or refuses it at once.
fn hold<'run, W: Write>(
    submission: Box<Submission<'run>>,
    outbox: &Outbox<W>,
    queue: &SyncSender<Job<'run>>,
) {
    let refusal = match outbox.admit(&submission.id) {
        Admission::Held(cancel) => {
            // The queue takes MAX_HELD and no more are held, so it has room.
            match queue.try_send(Job { submission, cancel }) {
                Ok(()) => {}
                Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) => {
                    let refused = overloaded(&job.submission);
                    let submission = &job.submission;
                    outbox.finish(&submission.id, submission.era, &job.cancel, &refused);
                }
            }
            return;
        }
        Admission::Reused => wire::error(
            &submission.id,
            wire::INVALID_REQUEST,
            "a request with this id is still running",
        ),
        Admission::Full => overloaded(&submission),
    };
    outbox.send(&refusal);
}

/// The reply to a task run past the bound.
fn overloaded(submission: &Submission<'_>) -> Value {
    let body = tools::tool_error(
        "task_overloaded",
        "20 tasks are already running or waiting; send this one again when one ends",
    );
    wire::result(&submission.id, submission.era.shape(body))
}

/// What one frame asks of the server.
enum Step<'run> {
    /// Nothing is owed.
    Silent,
    /// A reply the reader writes at once.
    Reply(Value),
    /// A task run for a runner.
    Run(Box<Submission<'run>>),
    /// The client cancelled the request with this id.
    Cancel(Value),
}

#[cfg(test)]
impl Step<'_> {
    /// The reply the reader would write at once, if this is one.
    fn reply(self) -> Option<Value> {
        match self {
            Self::Reply(reply) => Some(reply),
            Self::Silent | Self::Run(_) | Self::Cancel(_) => None,
        }
    }
}

/// Per-process state: only the legacy lifecycle keeps any; the stateless era keeps none.
/// The executor is read once and only borrowed.
struct Session<'run> {
    /// The initialize handshake, for clients that open with `initialize`.
    lifecycle: legacy::Lifecycle,
    /// What `larry_submit_task` runs on.
    executor: &'run tools::Executor,
}

impl<'run> Session<'run> {
    /// Maps one frame to what it asks for; silence when JSON-RPC calls for it.
    fn handle(&mut self, bytes: &[u8]) -> Step<'run> {
        let frame = match wire::object(bytes) {
            Ok(frame) => frame,
            Err(reply) => return Step::Reply(reply),
        };
        match wire::envelope(&frame) {
            Err(Some(reply)) => Step::Reply(reply),
            Ok(wire::Envelope::Request { id, method, params }) => self.request(id, method, params),
            Ok(wire::Envelope::Notification {
                method: "notifications/cancelled",
                params,
            }) => match params.and_then(|map| map.get("requestId")) {
                Some(id) => Step::Cancel(id.clone()),
                None => Step::Silent,
            },
            Err(None) | Ok(wire::Envelope::Notification { .. } | wire::Envelope::Response) => {
                Step::Silent
            }
        }
    }

    /// Answers one request, choosing the era from how the request opens.
    ///
    /// `initialize` is legacy. A request carrying the per-request version in
    /// `_meta` is stateless, whatever came before. Otherwise an open legacy
    /// session serves it (and `ping` before the handshake, which the legacy
    /// lifecycle allows). A stateless method with neither `_meta` nor a session
    /// lacks required fields; any other method is unknown.
    fn request(&mut self, id: &Value, method: &str, params: Option<&Map>) -> Step<'run> {
        if method == "initialize" {
            return Step::Reply(self.lifecycle.initialize(id, params));
        }
        if let Some(meta) = modern::stateless_meta(params) {
            return modern::request(id, method, meta, params, self.executor);
        }
        if self.lifecycle.is_open() || method == "ping" {
            return legacy::request(id, method, params, self.executor);
        }
        if modern::METHODS.contains(&method) {
            return Step::Reply(modern::missing_meta(id));
        }
        Step::Reply(wire::error(id, wire::METHOD_NOT_FOUND, "method not found"))
    }
}

/// `tools/list`: the declared tools, shaped for the era by `finish`; no cursor
/// is ever issued, so none is valid.
fn list_tools(id: &Value, params: Option<&Map>, finish: &dyn Fn(Value) -> Value) -> Value {
    if params.is_some_and(|map| map.contains_key("cursor")) {
        return wire::error(id, wire::INVALID_PARAMS, "invalid cursor");
    }
    wire::result(id, finish(tools::list()))
}

/// `tools/call`: an unknown tool or a malformed call is a protocol error; a
/// refusal comes back at once as a result with `isError` true, shaped for the
/// era; a task that passed goes to a runner.
fn call_tool<'run>(
    id: &Value,
    params: Option<&Map>,
    executor: &'run tools::Executor,
    era: Era,
) -> Step<'run> {
    let invalid = |message: &str| Step::Reply(wire::error(id, wire::INVALID_PARAMS, message));
    let Some(name) = params
        .and_then(|map| map.get("name"))
        .and_then(Value::as_str)
    else {
        return invalid("tools/call requires params.name as a string");
    };
    let none = Map::new();
    let arguments = match params.and_then(|map| map.get("arguments")) {
        None => &none,
        Some(value) => match value.as_object() {
            Some(map) => map,
            None => return invalid("params.arguments must be an object"),
        },
    };
    match tools::call(name, arguments, executor) {
        Some(tools::Call::Answered(outcome)) => Step::Reply(wire::result(id, era.shape(outcome))),
        Some(tools::Call::Run { task, settings }) => Step::Run(Box::new(Submission {
            id: id.clone(),
            era,
            task: *task,
            settings,
            progress: progress_token(params),
        })),
        None => invalid("unknown tool"),
    }
}

/// The `progressToken` of a request's `_meta`: a string or an integer (MCP,
/// Progress). Anything else asks for no progress.
fn progress_token(params: Option<&Map>) -> Option<Value> {
    let meta = params?.get("_meta")?.as_object()?;
    meta.get("progressToken")
        .filter(|token| wire::is_valid_id(token))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::{serve_bounded, supported_versions, tools::Executor};
    use crate::json_at::At;
    use lgwks_std::json::{self, Value};
    use std::io::Cursor;

    /// Serves `input` with no executor behind it and returns every reply line parsed.
    fn replies(input: &str, max: usize) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let mut out = Vec::new();
        let executor = Executor::Absent(crate::executor::ExecError::StateDirUnset);
        serve_bounded(
            Cursor::new(input.as_bytes().to_vec()),
            &mut out,
            max,
            &executor,
        )?;
        let mut parsed = Vec::new();
        for line in String::from_utf8(out)?.lines() {
            parsed.push(json::from_str(line)?);
        }
        Ok(parsed)
    }

    /// The legacy lifecycle, in order, with the notification silent.
    #[test]
    fn initialize_then_list_then_ping() -> Result<(), Box<dyn std::error::Error>> {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#,
            "\n",
        );
        let got = replies(input, 1_048_576)?;
        assert_eq!(got.len(), 3, "the notification gets no reply");
        let (initialized, listed, pinged) = (
            got.first().ok_or("the initialize reply")?,
            got.get(1).ok_or("the list reply")?,
            got.get(2).ok_or("the ping reply")?,
        );
        assert_eq!(
            *initialized.at("/result/protocolVersion")?,
            "2025-06-18",
            "version echoed"
        );
        assert_eq!(*listed.at("/id")?, "a", "string ids come back as strings");
        assert_eq!(
            *listed.at("/result/tools/0/name")?,
            "larry_submit_task",
            "tool listed"
        );
        assert!(
            !listed.holds("/result/resultType"),
            "a legacy result keeps the legacy shape"
        );
        assert_eq!(
            *pinged.at("/result")?,
            json::json!({}),
            "ping is an empty result"
        );
        Ok(())
    }

    /// A stateless request needs no handshake and gets the 2026-07-28 shape.
    #[test]
    fn stateless_list_needs_no_handshake() -> Result<(), Box<dyn std::error::Error>> {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#,
            "\n",
        );
        let got = replies(input, 1_048_576)?;
        let listed = got.first().ok_or("the list reply")?;
        assert_eq!(*listed.at("/result/resultType")?, "complete", "resultType");
        assert_eq!(*listed.at("/result/cacheScope")?, "public", "cache scope");
        assert!(
            listed
                .member("/result/ttlMs")
                .and_then(|found| found.as_u64())
                .is_some(),
            "ttlMs"
        );
        Ok(())
    }

    /// A stateless method without `_meta` is refused, an oversized line is
    /// refused, and the server keeps serving after both.
    #[test]
    fn missing_meta_and_oversized_are_refused_then_serving_continues()
    -> Result<(), Box<dyn std::error::Error>> {
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n\
                     xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n\
                     {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
        let got = replies(input, 64)?;
        let (unmeta, oversized, served) = (
            got.first().ok_or("the unmeta reply")?,
            got.get(1).ok_or("the oversized reply")?,
            got.get(2).ok_or("the ping reply")?,
        );
        assert_eq!(*unmeta.at("/error/code")?, -32602, "no _meta, no session");
        assert_eq!(*oversized.at("/error/code")?, -32600, "oversized");
        assert_eq!(*served.at("/id")?, 2, "still serving");
        Ok(())
    }

    /// The advertised list names the stateless revision first, then every legacy one.
    #[test]
    fn supported_versions_lead_with_the_newest() {
        assert_eq!(
            supported_versions(),
            [
                "2026-07-28",
                "2025-11-25",
                "2025-06-18",
                "2025-03-26",
                "2024-11-05"
            ],
            "newest first, legacy after"
        );
    }
}
