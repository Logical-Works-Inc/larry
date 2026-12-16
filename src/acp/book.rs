//! The sessions one `larry acp` process opened, shared by the reader thread (which numbers
//! prompts and flags cancels) and the agent. A holder that panics with the book locked may
//! leave a waiter, a cancel or a slot half written, so a poisoned book fails closed: every
//! session stops and every later change is refused (larry#960).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use lgwks_macros::Error;
use lgwks_std::json::{Map, Value};

use super::permission::Waiting;
use crate::mcp::wire::{self, Envelope};

/// One session this process opened.
#[derive(Debug)]
pub(super) struct Entry {
    /// The directory every command runs in.
    pub(super) cwd: PathBuf,
    /// How many `session/prompt` frames the reader has numbered for this session.
    pub(super) prompts: u64,
    /// How many `session/prompt` frames the agent has started for this session.
    /// Frames arrive in reader order, so a prompt's agent number is the reader's.
    pub(super) started: u64,
    /// The prompt numbers a `session/cancel` followed. A cancel binds to the prompt
    /// it follows, so a queued prompt never clears a running prompt's cancel
    /// (larry#338).
    pub(super) cancelled: BTreeSet<u64>,
    /// The client hung up, a reply could not be written or the book tore: every prompt stops.
    pub(super) abandoned: bool,
    /// The reader read a `session/close` for it: every prompt stops, and the agent's answer
    /// removes the session from the book (larry#411).
    pub(super) closing: bool,
    /// The permission ask the running prompt waits on; the reader answers it or,
    /// by dropping it, cancels it (larry#507).
    pub(super) waiting: Option<Waiting>,
}

impl Entry {
    /// Whether prompt `prompt_no` must stop.
    pub(super) fn stops(&self, prompt_no: u64) -> bool {
        self.abandoned || self.closing || self.cancelled.contains(&prompt_no)
    }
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

/// The sessions by id.
pub(super) type Sessions = BTreeMap<String, Entry>;
/// The sessions behind the one lock the reader and the agent share.
pub(super) type Book = Mutex<Sessions>;

/// A holder panicked with the book locked (larry#960).
#[derive(Debug, Error)]
#[error("the ACP session book is torn: a holder panicked, so every session stopped")]
pub(crate) struct Torn {}

impl Torn {
    /// The `-32603` reply to a request the torn book refuses.
    pub(super) fn reply(&self, id: &Value) -> Value {
        wire::error(id, wire::INTERNAL_ERROR, &self.to_string())
    }
}

/// Locks the book. The poison is read as a stop: every session is abandoned before the
/// refusal returns, and std keeps the poison, so every later lock is refused too.
///
/// # Errors
///
/// [`Torn`]: a holder panicked with the book locked.
pub(super) fn locked(book: &Book) -> Result<MutexGuard<'_, Sessions>, Torn> {
    book.lock().map_err(|poisoned| {
        abandon(&mut poisoned.into_inner());
        Torn {}
    })
}

/// Stops every prompt of `sessions` and drops every permission wait, which cancels it.
fn abandon(sessions: &mut Sessions) {
    for entry in sessions.values_mut() {
        entry.abandoned = true;
        entry.waiting = None;
    }
}

/// Marks every session abandoned, so every prompt running in this process stops:
/// the client that would read their replies is gone (larry#338).
pub(super) fn abandon_all(book: &Book) {
    // A torn book was abandoned whole by `locked` as it refused.
    if let Ok(mut sessions) = locked(book) {
        abandon(&mut sessions);
    }
}

/// Forgets the cancel decisions of prompts that ended; a queued prompt's decision
/// stays until that prompt runs (larry#338). A torn book keeps them: it stops every prompt.
pub(super) fn clear_finished(book: &Book, session: &str, through: u64) {
    if let Some(entry) = locked(book)
        .as_deref_mut()
        .ok()
        .and_then(|book| book.get_mut(session))
    {
        entry.cancelled = entry.cancelled.split_off(&through.saturating_add(1));
    }
}

/// Applies a frame's effect on a session's prompt numbers in stream order: a
/// `session/prompt` takes the next number, and a `session/cancel` binds to the
/// prompt it follows, so a queued prompt never clears a running one's cancel
/// (larry#338). A response to a pending permission ask is handed to it, and
/// only then is `true` answered: the frame is spent (larry#507). On a torn book
/// the frame goes on to the agent, which refuses it, and the tear is logged.
///
/// # Errors
///
/// The acknowledgement line for a cancel or a tear could not be written to the log.
pub(super) fn mark<L: Write>(bytes: &[u8], book: &Book, log: &mut L) -> io::Result<bool> {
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
    let mut sessions = match locked(book) {
        Ok(sessions) => sessions,
        Err(fault) => {
            writeln!(log, "larry acp: {fault}")?;
            return Ok(false);
        }
    };
    if let Some(entry) = sessions.get_mut(session) {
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
    drop(sessions);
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
/// one was: a response nobody asked for, or one a torn book dropped the wait of, is left
/// to the agent, which ignores it.
///
/// # Errors
///
/// An answer that came after its wait ended, or a tear, could not be logged.
fn answered<L: Write>(frame: &Map, book: &Book, log: &mut L) -> io::Result<bool> {
    let Some(id) = frame.get("id").and_then(Value::as_str) else {
        return Ok(false);
    };
    let waiting = match locked(book) {
        Ok(mut sessions) => sessions
            .values_mut()
            .find_map(|entry| entry.waiting.take_if(|waiting| waiting.request == id)),
        Err(fault) => {
            writeln!(log, "larry acp: {fault}")?;
            return Ok(false);
        }
    };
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
