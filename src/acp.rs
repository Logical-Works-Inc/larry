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
//! Nothing runs before the client answers `session/request_permission` (larry#507,
//! `permission`). A command runs on this host only where the host proves a
//! container; otherwise it runs in a confined copy of the session's directory,
//! and the change reaches the directory only after a second ask.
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
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SendError, SyncSender, sync_channel};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use lgwks_macros::Error;
use lgwks_std::json::{Map, Value, json};

use crate::executor::{
    ExecError, Isolation, Observer, SessionDoor, Settings, container_proof, run_session,
};
use crate::faults::Faults;
use crate::mcp::wire::{self, Envelope, Frame};

/// The `session/request_permission` ask (larry#507).
mod permission;
/// A running prompt's updates and its observer.
mod updates;
use updates::Updates;

/// The one protocol version Larry speaks; any other request is answered with it.
const PROTOCOL_VERSION: u64 = 1;
/// Most sessions one process opens.
const MAX_SESSIONS: usize = 16;
/// Most frames read ahead while a prompt runs.
const INBOX: usize = 64;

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
    /// The permission ask the running prompt waits on; the reader answers it or,
    /// by dropping it, cancels it (larry#507).
    waiting: Option<permission::Waiting>,
}

impl Entry {
    /// Whether prompt `prompt_no` must stop.
    fn stops(&self, prompt_no: u64) -> bool {
        self.abandoned || self.closing || self.cancelled.contains(&prompt_no)
    }
}

/// What this process settled about its host as it started (larry#507).
#[derive(Debug, Clone, Copy)]
struct Host {
    /// Where an allowed command runs.
    isolation: Isolation,
    /// How long a permission ask waits for the client.
    wait: Duration,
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
/// The reader or the writer failed, or `LARRY_ACP_PERMISSION_MS` names no bound; a
/// malformed or oversized frame is answered, never an error.
pub fn serve<R: BufRead + Send, W: Write>(reader: R, writer: W) -> io::Result<()> {
    let (wait, settings) = match crate::executor::process_env() {
        Ok(read) => (permission::wait(&read)?, Settings::remote_from_env(read)),
        // Every prompt is refused with this fault, so nothing is ever asked.
        Err(cause) => (permission::DEFAULT_WAIT, Err(cause)),
    };
    let host = Host {
        isolation: prove(Path::new("/"), &mut io::stderr())?,
        wait,
    };
    serve_bounded(
        reader,
        writer,
        wire::MAX_FRAME_BYTES,
        &settings,
        host,
        io::stderr(),
    )
}

/// Where an allowed command runs on the host whose root is `root`: the container
/// proof, said on `log`. A proof that cannot be read proves nothing.
///
/// # Errors
///
/// The log could not be written.
fn prove<L: Write>(root: &Path, log: &mut L) -> io::Result<Isolation> {
    let proof = match container_proof(root) {
        Ok(proof) => proof,
        Err(cause) => {
            writeln!(
                log,
                "larry acp: the container proof could not be read: {cause}"
            )?;
            None
        }
    };
    match proof {
        Some(proof) => writeln!(
            log,
            "larry acp: a container is proven by {}; an allowed command runs on this host",
            proof.name()
        )?,
        None => writeln!(
            log,
            "larry acp: no container is proven; an allowed command runs in a confined copy"
        )?,
    }
    Ok(Isolation::proven(proof))
}

/// `serve` with an explicit frame bound, settings, host and log, so a unit test can use its own.
fn serve_bounded<R, W, L>(
    reader: R,
    mut writer: W,
    max: usize,
    settings: &Result<Settings, ExecError>,
    host: Host,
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
            host,
            book: &book,
            initialized: false,
            opened: 0,
            requests: 0,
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
        if let Ok(Frame::Line(ref bytes)) = frame {
            match mark(bytes, book, &mut log) {
                // A permission answer goes to the prompt that waits on it, never to
                // the inbox that prompt is not reading (larry#507).
                Ok(true) => continue,
                Ok(false) => {}
                // The cancel flag is kept; only the observable acknowledgement is
                // missing, and the stream is not ended for it (larry#343).
                Err(cause) => {
                    unlogged.get_or_insert(cause);
                }
            }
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
/// (larry#338). A response to a pending permission ask is handed to it, and
/// only then is `true` answered: the frame is spent (larry#507).
///
/// # Errors
///
/// The acknowledgement line for a cancel could not be written to the log.
fn mark<L: Write>(bytes: &[u8], book: &Book, log: &mut L) -> io::Result<bool> {
    let Ok(frame) = wire::object(bytes) else {
        return Ok(false);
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
        Ok(Envelope::Response) => return answered(&frame, book, log),
        _ => return Ok(false),
    };
    let Some(session) = params.get("sessionId").and_then(Value::as_str) else {
        return Ok(false);
    };
    if let Some(entry) = locked(book).get_mut(session) {
        match kind {
            Mark::Cancel => {
                entry.cancelled.insert(entry.prompts);
                if entry
                    .waiting
                    .as_ref()
                    .is_some_and(|waiting| waiting.prompt_no == entry.prompts)
                {
                    entry.waiting = None;
                }
            }
            Mark::Prompt => entry.prompts = entry.prompts.saturating_add(1),
            Mark::Close => {
                entry.closing = true;
                entry.waiting = None;
            }
        }
    }
    let requested = match kind {
        Mark::Cancel => "cancel",
        Mark::Close => "close",
        Mark::Prompt => return Ok(false),
    };
    // The stop is recorded; the log line is the observable acknowledgement that it was
    // read, and a failed write is reported.
    writeln!(log, "larry acp: session {session} {requested} requested")?;
    Ok(false)
}

/// Hands the response `frame` to the prompt waiting on its id, and says whether
/// one was: a response nobody asked for is left to the agent, which ignores it.
///
/// # Errors
///
/// An answer that came after its wait ended could not be logged.
fn answered<L: Write>(frame: &Map, book: &Book, log: &mut L) -> io::Result<bool> {
    let Some(id) = frame.get("id").and_then(Value::as_str) else {
        return Ok(false);
    };
    let waiting = locked(book)
        .values_mut()
        .find_map(|entry| entry.waiting.take_if(|waiting| waiting.request == id));
    let Some(waiting) = waiting else {
        return Ok(false);
    };
    if let Err(cause) = waiting.answer.try_send(frame.clone()) {
        writeln!(
            log,
            "larry acp: an answer to {id} found its wait over: {cause}"
        )?;
    }
    Ok(true)
}

/// Marks every session abandoned, so every prompt running in this process stops:
/// the client that would read their replies is gone (larry#338).
fn abandon_all(book: &Book) {
    for entry in locked(book).values_mut() {
        entry.abandoned = true;
        entry.waiting = None;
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
    /// Where commands run and how long an ask waits.
    host: Host,
    /// The sessions this process opened.
    book: &'run Book,
    /// Whether `initialize` has been answered.
    initialized: bool,
    /// Sessions opened so far; the next session id's counter.
    opened: u64,
    /// Permission requests sent so far; no two share an id.
    requests: u64,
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
                waiting: None,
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
        let mut updates = Updates::new(
            out,
            session,
            self.book,
            prompt_no,
            self.host.wait,
            &mut self.requests,
            channel_of(self.settings),
        );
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
        let reply = match run_session(
            &instruction,
            &cwd,
            &settings,
            self.host.isolation,
            &mut updates,
            SessionDoor::Tenant,
        ) {
            Ok(ended) => {
                // A prompt cancelled at the ask for its change is cancelled, however
                // the session had ended.
                let stop = if updates.cancelled() {
                    "cancelled"
                } else {
                    ended.stop.name()
                };
                stopped(id, stop, Some(ended.report.json()))
            }
            Err(ExecError::Session(cause)) => {
                wire::error(id, wire::INVALID_PARAMS, &cause.to_string())
            }
            Err(cause @ (ExecError::Route(_) | ExecError::Confine(_))) => {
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
#[derive(Debug, Clone, PartialEq, Eq, Error)]
enum PromptFault {
    /// `prompt` is missing or not an array.
    #[error("prompt must be an array of content blocks")]
    NotAnArray,
    /// `prompt` is an empty array.
    #[error("prompt must not be empty")]
    Empty,
    /// A block of a type Larry does not declare (image, audio), named.
    #[error("unsupported content block: {0}")]
    Unsupported(String),
    /// A block lacks its text, or a resource link its name or URI.
    #[error("a content block is missing its text")]
    MissingText,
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

#[cfg(test)]
#[path = "acp/sim_acp.rs"]
mod sim;
#[cfg(test)]
#[path = "acp/sim_permission.rs"]
mod sim_permission;
#[cfg(test)]
mod tests;
