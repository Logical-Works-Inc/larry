//! `larry acp`: Larry as an Agent Client Protocol agent on stdio (larry#93), the
//! surface Harbor's generic `acp` agent runs Terminal-Bench 2.0 tasks through,
//! beside Claude Code, Codex CLI and OpenHands, with no Python anywhere.
//!
//! Written from the Agent Client Protocol, protocol version 1: `initialize`
//! (version negotiation and capabilities), `session/new` (an absolute `cwd`, the
//! `mcpServers` list, a unique session id), `session/prompt` (content blocks in,
//! `session/update` notifications out, one `stopReason` back), the
//! `session/cancel` notification and `session/close` (`sessionCapabilities.close`,
//! stabilized 2026-04-23), which stops the session's prompts and frees its slot. A prompt runs one terminal session
//! (`executor::run_session`): every command is a `tool_call` of kind `execute`
//! and its `tool_call_update`, the model's summary is an `agent_message_chunk`,
//! and the result's `_meta.larry.report` is the sealed report `larry verify` checks.
//!
//! Larry connects to none of the `mcpServers` a client names and advertises no
//! authentication method, no `loadSession`, and no image or audio input. Framing
//! and envelope checks are `larry mcp`'s own (`mcp::wire`). A reader thread holds
//! the input so a `session/cancel` lands while a prompt runs: it numbers each
//! prompt and binds a cancel to the prompt it follows, so a queued prompt never
//! clears a running one's cancel, and it logs one line on standard error, which
//! ACP leaves to the agent. End of input, or a reply that cannot be written,
//! abandons every live session so a client that dies stops its runs (larry#338).
//! The inbox between the two holds at most 64 frames, so a client that floods
//! while a prompt runs waits on its own pipe; a process holds at most 16 open sessions, and a
//! closed session holds none (larry#411).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SendError, SyncSender, sync_channel};
use std::sync::{Mutex, MutexGuard};

use lgwks_macros::Error;
use lgwks_std::json::{Map, Value, json};

use crate::executor::{
    Approval, ExecError, Isolation, Observer, SessionDoor, Settings, run_session,
};
use crate::faults::Faults;
use crate::mcp::wire::{self, Envelope, Frame};

/// The one protocol version Larry speaks; any other request is answered with it.
const PROTOCOL_VERSION: u64 = 1;
/// Most sessions one process opens.
const MAX_SESSIONS: usize = 16;
/// Most frames read ahead while a prompt runs.
const INBOX: usize = 64;
/// Longest tool-call title, in characters: the command's first line, cut.
const MAX_TITLE_CHARS: usize = 256;

/// One session this process opened.
#[derive(Debug)]
struct Entry {
    /// The directory every command runs in.
    cwd: PathBuf,
    /// How many `session/prompt` frames the reader has numbered for this session.
    prompts: u64,
    /// How many `session/prompt` frames the agent has started for this session.
    /// Frames arrive in reader order, so a prompt's agent number is the reader's.
    started: u64,
    /// The prompt numbers a `session/cancel` followed. A cancel binds to the prompt
    /// it follows, so a queued prompt never clears a running prompt's cancel
    /// (larry#338).
    cancelled: BTreeSet<u64>,
    /// The client hung up or a reply could not be written: every prompt stops.
    abandoned: bool,
    /// The reader read a `session/close` for it: every prompt stops, and the agent's answer
    /// removes the session from the book (larry#411).
    closing: bool,
}

/// What a frame the reader reads does to its session, in stream order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// `session/prompt`: the session's next prompt number.
    Prompt,
    /// `session/cancel`: binds to the prompt it follows (larry#338).
    Cancel,
    /// `session/close`: stops every prompt of the session (larry#411).
    Close,
}

/// The sessions, shared by the reader thread (which flags cancels) and the agent.
type Book = Mutex<BTreeMap<String, Entry>>;

/// Lock, recovering the map if a holder panicked: a flag is a plain bool.
fn locked(book: &Book) -> MutexGuard<'_, BTreeMap<String, Entry>> {
    match book.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Serves ACP until the reader reaches end of input. The executor's settings are
/// read from the environment once, as the process starts; a prompt on a process
/// whose settings were refused ends as a refusal naming why.
///
/// # Errors
///
/// The reader or the writer failed; a malformed or oversized frame is answered, never an error.
pub fn serve<R: BufRead + Send, W: Write>(reader: R, writer: W) -> io::Result<()> {
    let settings = crate::executor::process_env().and_then(Settings::remote_from_env);
    serve_bounded(
        reader,
        writer,
        wire::MAX_FRAME_BYTES,
        &settings,
        io::stderr(),
    )
}

/// `serve` with an explicit frame bound, settings and log, so a unit test can use its own.
fn serve_bounded<R, W, L>(
    reader: R,
    mut writer: W,
    max: usize,
    settings: &Result<Settings, ExecError>,
    log: L,
) -> io::Result<()>
where
    R: BufRead + Send,
    W: Write,
    L: Write + Send,
{
    let book: Book = Mutex::new(BTreeMap::new());
    let (sender, inbox) = sync_channel::<io::Result<Frame>>(INBOX);
    std::thread::scope(|scope| {
        let book_ref = &book;
        let reader_thread = scope.spawn(move || read_loop(reader, max, book_ref, &sender, log));
        let mut agent = Agent {
            settings,
            book: &book,
            initialized: false,
            opened: 0,
        };
        let mut failed: Option<io::Error> = None;
        // The loop ends when the reader ends; a write fault stops replies but keeps
        // draining, so the reader is never left blocked on a full inbox.
        for received in &inbox {
            let frame = match received {
                Ok(frame) => frame,
                Err(cause) => {
                    failed.get_or_insert(cause);
                    continue;
                }
            };
            if failed.is_some() {
                continue;
            }
            let written = match frame {
                Frame::End => continue,
                Frame::Oversized => send(
                    &mut writer,
                    &wire::error(
                        &Value::Null,
                        wire::INVALID_REQUEST,
                        "frame exceeds the size limit and was discarded",
                    ),
                    &channel_of(settings),
                ),
                Frame::Line(bytes) => agent.handle(&bytes, &mut writer),
            };
            if let Err(cause) = written {
                failed = Some(cause);
                // A reply the client cannot read is a client that is gone: every
                // live session stops instead of running on to its bound (larry#338).
                abandon_all(&book);
            }
        }
        // The reader's own fault is joined here: a log write that never landed or an inbox
        // that closed is reported, never dropped by the scoped spawn (larry#343).
        let read_fault = match reader_thread.join() {
            Ok(Ok(())) => None,
            Ok(Err(ReadFault::Log(cause))) => Some(cause),
            Ok(Err(fault @ ReadFault::Inbox(_))) => {
                Some(io::Error::new(io::ErrorKind::BrokenPipe, fault))
            }
            Err(payload) => {
                let text = format!(
                    "the ACP reader panicked: {}",
                    crate::panic_text(payload.as_ref())
                );
                Some(io::Error::other(text))
            }
        };
        if let Some(cause) = read_fault {
            return Err(cause);
        }
        if let Some(cause) = failed {
            return Err(cause);
        }
        Ok(())
    })
}

/// Why the reader stopped serving: the inbox closed under it, or a cancel's
/// acknowledgement could not be written (larry#343).
#[derive(Debug, Error)]
enum ReadFault {
    /// The agent's receiver was dropped before the reader finished.
    #[error("the ACP inbox closed: {0}")]
    Inbox(#[source] SendError<io::Result<Frame>>),
    /// The cancel acknowledgement line could not be logged.
    #[error("the ACP log line could not be written: {0}")]
    Log(#[source] io::Error),
}

/// Reads frames into the inbox until end of input, numbering each prompt and
/// binding each cancel on the way so it lands while a prompt runs.
///
/// # Errors
///
/// The inbox closed before the reader finished, or a cancel's acknowledgement could not
/// be logged: the first such fault is returned when the stream ends, and the reader keeps
/// serving every frame before it (larry#343).
fn read_loop<R: BufRead, L: Write>(
    mut reader: R,
    max: usize,
    book: &Book,
    inbox: &SyncSender<io::Result<Frame>>,
    mut log: L,
) -> Result<(), ReadFault> {
    let mut unlogged: Option<io::Error> = None;
    loop {
        let frame = wire::read_frame(&mut reader, max);
        let end = !matches!(frame, Ok(Frame::Line(_) | Frame::Oversized));
        if let Ok(Frame::Line(ref bytes)) = frame
            && let Err(cause) = mark(bytes, book, &mut log)
        {
            // The cancel flag is kept; only the observable acknowledgement is missing, and
            // the stream is not ended for it (larry#343).
            unlogged.get_or_insert(cause);
        }
        if let Err(cause) = inbox.send(frame) {
            return Err(ReadFault::Inbox(cause));
        }
        if end {
            // End of input, or a read fault, is a client that is gone: every live
            // session stops instead of running on to its bound (larry#338).
            abandon_all(book);
            return match unlogged {
                Some(cause) => Err(ReadFault::Log(cause)),
                None => Ok(()),
            };
        }
    }
}

/// Applies a frame's effect on a session's prompt numbers in stream order: a
/// `session/prompt` takes the next number, and a `session/cancel` binds to the
/// prompt it follows, so a queued prompt never clears a running one's cancel
/// (larry#338).
///
/// # Errors
///
/// The acknowledgement line for a cancel could not be written to the log.
fn mark<L: Write>(bytes: &[u8], book: &Book, log: &mut L) -> io::Result<()> {
    let Ok(frame) = wire::object(bytes) else {
        return Ok(());
    };
    let (kind, params) = match wire::envelope(&frame) {
        Ok(Envelope::Notification {
            method: "session/cancel",
            params: Some(params),
        }) => (Mark::Cancel, params),
        Ok(Envelope::Request {
            method: "session/prompt",
            params: Some(params),
            ..
        }) => (Mark::Prompt, params),
        Ok(Envelope::Request {
            method: "session/close",
            params: Some(params),
            ..
        }) => (Mark::Close, params),
        _ => return Ok(()),
    };
    let Some(session) = params.get("sessionId").and_then(Value::as_str) else {
        return Ok(());
    };
    if let Some(entry) = locked(book).get_mut(session) {
        match kind {
            Mark::Cancel => {
                entry.cancelled.insert(entry.prompts);
            }
            Mark::Prompt => entry.prompts = entry.prompts.saturating_add(1),
            Mark::Close => entry.closing = true,
        }
    }
    let requested = match kind {
        Mark::Cancel => "cancel",
        Mark::Close => "close",
        Mark::Prompt => return Ok(()),
    };
    // The stop is recorded; the log line is the observable acknowledgement that it was
    // read, and a failed write is reported.
    writeln!(log, "larry acp: session {session} {requested} requested")
}

/// Marks every session abandoned, so every prompt running in this process stops:
/// the client that would read their replies is gone (larry#338).
fn abandon_all(book: &Book) {
    for entry in locked(book).values_mut() {
        entry.abandoned = true;
    }
}

/// Forgets the cancel decisions of prompts that ended; a queued prompt's decision
/// stays until that prompt runs (larry#338).
fn clear_finished(book: &Book, session: &str, through: u64) {
    if let Some(entry) = locked(book).get_mut(session) {
        entry.cancelled = entry.cancelled.split_off(&through.saturating_add(1));
    }
}

/// Writes one message as its line and flushes; a reply that cannot be encoded is one event
/// on `faults` (larry#515).
fn send<W: Write>(out: &mut W, value: &Value, faults: &Faults) -> io::Result<()> {
    out.write_all(&wire::encode(value, faults))?;
    out.flush()
}

/// The channel of this connection's secondary faults: its state directory's, or one that
/// names none when the settings were refused (larry#515).
fn channel_of(settings: &Result<Settings, ExecError>) -> Faults {
    match *settings {
        Ok(ref settings) => settings.faults().clone(),
        Err(_) => Faults::operator(None),
    }
}

/// The agent's side of one connection.
struct Agent<'run> {
    /// The executor's settings, or why they were refused.
    settings: &'run Result<Settings, ExecError>,
    /// The sessions this process opened.
    book: &'run Book,
    /// Whether `initialize` has been answered.
    initialized: bool,
    /// Sessions opened so far; the next session id's counter.
    opened: u64,
}

impl Agent<'_> {
    /// Answers one frame: a request gets one reply, written after any notifications
    /// its prompt sent; a notification or a response gets none.
    fn handle<W: Write>(&mut self, bytes: &[u8], out: &mut W) -> io::Result<()> {
        let faults = channel_of(self.settings);
        let frame = match wire::object(bytes) {
            Ok(frame) => frame,
            Err(reply) => return send(out, &reply, &faults),
        };
        match wire::envelope(&frame) {
            Err(Some(reply)) => send(out, &reply, &faults),
            Err(None) | Ok(Envelope::Notification { .. } | Envelope::Response) => Ok(()),
            Ok(Envelope::Request { id, method, params }) => {
                let reply = self.request(id, method, params, out)?;
                send(out, &reply, &faults)
            }
        }
    }

    /// The reply to one request.
    fn request<W: Write>(
        &mut self,
        id: &Value,
        method: &str,
        params: Option<&Map>,
        out: &mut W,
    ) -> io::Result<Value> {
        if method == "initialize" {
            return Ok(self.initialize(id, params));
        }
        if !self.initialized {
            return Ok(wire::error(
                id,
                wire::INVALID_REQUEST,
                "initialize must come first",
            ));
        }
        Ok(match method {
            "authenticate" => wire::error(
                id,
                wire::INVALID_PARAMS,
                "Larry advertises no authentication method",
            ),
            "session/new" => self.new_session(id, params),
            "session/close" => self.close_session(id, params),
            "session/prompt" => return self.prompt(id, params, out),
            _ => wire::error(id, wire::METHOD_NOT_FOUND, "method not found"),
        })
    }

    /// `initialize`: version 1 whatever was asked, and what Larry offers.
    fn initialize(&mut self, id: &Value, params: Option<&Map>) -> Value {
        if self.initialized {
            return wire::error(id, wire::INVALID_REQUEST, "initialize was already answered");
        }
        if params
            .and_then(|map| map.get("protocolVersion"))
            .and_then(Value::as_u64)
            .is_none()
        {
            return wire::error(
                id,
                wire::INVALID_PARAMS,
                "protocolVersion must be a non-negative integer",
            );
        }
        self.initialized = true;
        wire::result(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "agentCapabilities": {
                    "loadSession": false,
                    "sessionCapabilities": { "close": {} },
                    "promptCapabilities": { "image": false, "audio": false, "embeddedContext": true },
                    "mcpCapabilities": { "http": false, "sse": false }
                },
                "authMethods": [],
                "agentInfo": { "name": "larry", "title": "Larry", "version": env!("CARGO_PKG_VERSION") }
            }),
        )
    }

    /// `session/new`: an absolute directory and the server list, under the session bound.
    fn new_session(&mut self, id: &Value, params: Option<&Map>) -> Value {
        let Some(cwd) = params
            .and_then(|map| map.get("cwd"))
            .and_then(Value::as_str)
        else {
            return wire::error(id, wire::INVALID_PARAMS, "cwd must be a string");
        };
        let cwd = Path::new(cwd);
        if !cwd.is_absolute() {
            return wire::error(id, wire::INVALID_PARAMS, "cwd must be an absolute path");
        }
        if !cwd.is_dir() {
            return wire::error(id, wire::INVALID_PARAMS, "cwd is not a directory");
        }
        if !params
            .and_then(|map| map.get("mcpServers"))
            .is_some_and(|servers| servers.as_array().is_some())
        {
            return wire::error(id, wire::INVALID_PARAMS, "mcpServers must be an array");
        }
        // An abandoned session keeps its slot: the reader abandons every session at end of
        // input while frames sent before it still wait here, so freeing one would answer them
        // by thread timing, not stream order (larry#411, ADR 0102).
        let mut book = locked(self.book);
        if book.len() >= MAX_SESSIONS {
            return wire::error(
                id,
                wire::INVALID_REQUEST,
                "this process already holds 16 sessions, its bound",
            );
        }
        let session = format!("larry-{}-{}", std::process::id(), self.opened);
        self.opened = self.opened.saturating_add(1);
        book.insert(
            session.clone(),
            Entry {
                cwd: cwd.to_path_buf(),
                prompts: 0,
                started: 0,
                cancelled: BTreeSet::new(),
                abandoned: false,
                closing: false,
            },
        );
        wire::result(id, json!({ "sessionId": session }))
    }

    /// `session/close` (ACP v1): the reader stopped the session's prompts as it read the frame,
    /// so the session leaves the book and frees its slot. An unknown or already closed id gets
    /// the same empty result, as the protocol asks (larry#411).
    fn close_session(&self, id: &Value, params: Option<&Map>) -> Value {
        let Some(session) = params
            .and_then(|map| map.get("sessionId"))
            .and_then(Value::as_str)
        else {
            return wire::error(id, wire::INVALID_PARAMS, "sessionId must be a string");
        };
        locked(self.book).remove(session);
        wire::result(id, json!({}))
    }

    /// `session/prompt`: runs one terminal session and answers with its stop reason.
    fn prompt<W: Write>(
        &mut self,
        id: &Value,
        params: Option<&Map>,
        out: &mut W,
    ) -> io::Result<Value> {
        let Some(session) = params
            .and_then(|map| map.get("sessionId"))
            .and_then(Value::as_str)
        else {
            return Ok(wire::error(
                id,
                wire::INVALID_PARAMS,
                "sessionId must be a string",
            ));
        };
        // This prompt's number, in the order the reader numbered the same
        // `session/prompt` frames (larry#338).
        let (cwd, prompt_no) = match locked(self.book).get_mut(session) {
            Some(entry) => {
                entry.started = entry.started.saturating_add(1);
                (entry.cwd.clone(), entry.started)
            }
            None => return Ok(wire::error(id, wire::INVALID_PARAMS, "unknown session")),
        };
        let instruction = match instruction(params) {
            Ok(text) => text,
            Err(fault) => return Ok(wire::error(id, wire::INVALID_PARAMS, &fault.to_string())),
        };
        let mut updates = Updates {
            out,
            session,
            book: self.book,
            prompt_no,
            failed: None,
            faults: channel_of(self.settings),
        };
        let mut settings = match *self.settings {
            Ok(ref settings) => settings.clone(),
            Err(ref reason) => {
                updates.message(&reason.to_string());
                clear_finished(self.book, session, prompt_no);
                return updates.close(stopped(id, "refusal", None));
            }
        };
        if let Err(cause) = settings.refresh_remote_policy() {
            updates.message(&cause.to_string());
            clear_finished(self.book, session, prompt_no);
            return updates.close(wire::error(id, wire::INTERNAL_ERROR, &cause.to_string()));
        }
        // `larry acp` runs on the operator's isolated host under `model.command` (larry#93).
        let reply = match run_session(
            &instruction,
            &cwd,
            &settings,
            Isolation::Host,
            &mut updates,
            SessionDoor::Tenant,
        ) {
            Ok(ended) => stopped(id, ended.stop.name(), Some(ended.report.json())),
            Err(ExecError::Session(cause)) => {
                wire::error(id, wire::INVALID_PARAMS, &cause.to_string())
            }
            Err(cause @ ExecError::Route(_)) => {
                updates.message(&cause.to_string());
                stopped(id, "refusal", None)
            }
            Err(cause) => wire::error(id, wire::INTERNAL_ERROR, &cause.to_string()),
        };
        clear_finished(self.book, session, prompt_no);
        updates.close(reply)
    }
}

/// The prompt result: the stop reason, and the sealed report when one was made.
fn stopped(id: &Value, reason: &str, report: Option<&Value>) -> Value {
    match report {
        Some(report) => wire::result(
            id,
            json!({ "stopReason": reason, "_meta": { "larry": { "report": report } } }),
        ),
        None => wire::result(id, json!({ "stopReason": reason })),
    }
}

/// Why a prompt's content blocks carry no instruction; its text is the -32602 message.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PromptFault {
    /// `prompt` is missing or not an array.
    NotAnArray,
    /// `prompt` is an empty array.
    Empty,
    /// A block of a type Larry does not declare (image, audio), named.
    Unsupported(String),
    /// A block lacks its text, or a resource link its name or URI.
    MissingText,
}

impl fmt::Display for PromptFault {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::NotAnArray => out.write_str("prompt must be an array of content blocks"),
            Self::Empty => out.write_str("prompt must not be empty"),
            Self::Unsupported(ref kind) => write!(out, "unsupported content block: {kind}"),
            Self::MissingText => out.write_str("a content block is missing its text"),
        }
    }
}

/// The instruction a prompt's content blocks carry: text, an embedded resource's
/// text, and a resource link's name and URI, in order, a blank line between them.
fn instruction(params: Option<&Map>) -> Result<String, PromptFault> {
    let Some(blocks) = params
        .and_then(|map| map.get("prompt"))
        .and_then(Value::as_array)
    else {
        return Err(PromptFault::NotAnArray);
    };
    if blocks.is_empty() {
        return Err(PromptFault::Empty);
    }
    let mut parts: Vec<String> = Vec::with_capacity(blocks.len());
    for block in blocks {
        let field = |key: &str| block.get(key).and_then(Value::as_str);
        let part = match field("type") {
            Some("text") => field("text").map(str::to_owned),
            Some("resource") => block
                .get("resource")
                .and_then(|resource| resource.get("text"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            Some("resource_link") => match (field("name"), field("uri")) {
                (Some(name), Some(uri)) => Some(format!("{name}: {uri}")),
                _ => None,
            },
            Some(other) => return Err(PromptFault::Unsupported(other.to_owned())),
            None => None,
        };
        match part {
            Some(text) => parts.push(text),
            None => return Err(PromptFault::MissingText),
        }
    }
    Ok(parts.join("\n\n"))
}

/// A running prompt's `session/update` stream.
struct Updates<'a, W: Write> {
    /// The protocol stream.
    out: &'a mut W,
    /// The session the updates belong to.
    session: &'a str,
    /// Where the reader thread numbers prompts and flags a cancel.
    book: &'a Book,
    /// This prompt's number: a cancel binds to it, never to a later prompt.
    prompt_no: u64,
    /// The first write fault; nothing more is written after it.
    failed: Option<io::Error>,
    /// Where an update that cannot be encoded is told.
    faults: Faults,
}

impl<W: Write> Updates<'_, W> {
    /// Sends one `session/update` unless an earlier write failed.
    fn update(&mut self, update: &Value) {
        if self.failed.is_some() {
            return;
        }
        let frame = wire::notification(
            "session/update",
            json!({ "sessionId": self.session, "update": update }),
        );
        if let Err(cause) = send(&mut *self.out, &frame, &self.faults) {
            self.failed = Some(cause);
            // The client can no longer read a reply: it is gone, so every live
            // session stops rather than running to its bound (larry#338).
            abandon_all(self.book);
        }
    }

    /// The prompt's reply, or the write fault that ended its stream.
    fn close(self, reply: Value) -> io::Result<Value> {
        match self.failed {
            Some(cause) => Err(cause),
            None => Ok(reply),
        }
    }
}

impl<W: Write> Observer for Updates<'_, W> {
    /// Runs every command: `larry acp` runs only where the operator granted
    /// `model.command`, inside a container that isolates the commands (larry#93),
    /// and Harbor has no person to ask.
    fn approve(&mut self, _step: usize, _command: &str) -> Approval {
        Approval::Run
    }

    fn started(&mut self, step: usize, command: &str) {
        let title: String = command
            .lines()
            .next()
            .into_iter()
            .flat_map(str::chars)
            .take(MAX_TITLE_CHARS)
            .collect();
        self.update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": format!("larry-{step}"),
            "title": title,
            "kind": "execute",
            "status": "in_progress",
            "rawInput": { "command": command }
        }));
    }

    fn finished(&mut self, step: usize, observation: &str, passed: bool) {
        let status = if passed { "completed" } else { "failed" };
        self.update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": format!("larry-{step}"),
            "status": status,
            "content": [{ "type": "content", "content": { "type": "text", "text": observation } }]
        }));
    }

    fn message(&mut self, text: &str) {
        self.update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text }
        }));
    }

    /// A host session has no copy to hand back, so nothing is ever reviewed or applied here.
    fn handed(&mut self, line: &str, _applied: bool) {
        self.message(line);
    }

    fn cancelled(&self) -> bool {
        locked(self.book).get(self.session).is_some_and(|entry| {
            entry.abandoned || entry.closing || entry.cancelled.contains(&self.prompt_no)
        })
    }
}

#[cfg(test)]
#[path = "acp/sim_acp.rs"]
mod sim;
#[cfg(test)]
mod tests;
