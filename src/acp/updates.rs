//! A running prompt's side of the stream: what the client is told and asked
//! while a terminal session runs (larry#93, larry#507).

use std::io::{self, Write};
use std::time::Duration;

use lgwks_std::json::{Value, json};

use super::{Book, Torn, abandon_all, locked, send};
use crate::executor::{Approval, Handoff, Observer};
use crate::faults::Faults;
use crate::mcp::wire;

/// Longest tool-call title, in characters: the command's first line, cut.
const MAX_TITLE_CHARS: usize = 256;

/// A running prompt's `session/update` stream and permission asks.
pub(super) struct Updates<'a, W: Write> {
    /// The protocol stream.
    out: &'a mut W,
    /// The session the updates belong to.
    pub(super) session: &'a str,
    /// Where the reader thread numbers prompts and flags a cancel.
    pub(super) book: &'a Book,
    /// This prompt's number: a cancel binds to it, never to a later prompt.
    pub(super) prompt_no: u64,
    /// The first write fault; nothing more is written after it.
    pub(super) failed: Option<io::Error>,
    /// How long an ask waits for the client.
    pub(super) wait: Duration,
    /// The connection's count of permission requests.
    pub(super) requests: &'a mut u64,
    /// Whether the client allowed every step of this prompt.
    pub(super) always: bool,
    /// Steps the client rejected: each holds a tool-call id no later step takes.
    pub(super) rejected: usize,
    /// The diff a confined session offers to apply.
    pub(super) change: String,
    /// Where a frame that cannot be encoded is told (larry#515).
    faults: Faults,
}

/// The title of a tool call: the command's first line, cut at its bound and
/// marked when anything is left out.
pub(super) fn title(command: &str) -> String {
    let mut lines = command.lines();
    let mut first = lines.next().into_iter().flat_map(str::chars);
    let mut title: String = first.by_ref().take(MAX_TITLE_CHARS).collect();
    if first.next().is_some() || lines.next().is_some() {
        title.push_str(" […]");
    }
    title
}

impl<'a, W: Write> Updates<'a, W> {
    /// The stream of prompt `prompt_no` of `session`, nothing allowed yet.
    pub(super) fn new(
        out: &'a mut W,
        session: &'a str,
        book: &'a Book,
        prompt_no: u64,
        wait: Duration,
        requests: &'a mut u64,
        faults: Faults,
    ) -> Self {
        Self {
            out,
            session,
            book,
            prompt_no,
            failed: None,
            wait,
            requests,
            always: false,
            rejected: 0,
            change: String::new(),
            faults,
        }
    }

    /// The tool-call id of step `step`.
    pub(super) fn call_id(&self, step: usize) -> String {
        format!("larry-{}", step.saturating_add(self.rejected))
    }

    /// Sends one `session/update`.
    pub(super) fn update(&mut self, update: &Value) {
        self.write(&wire::notification(
            "session/update",
            json!({ "sessionId": self.session, "update": update }),
        ));
    }

    /// Writes one frame unless an earlier write failed.
    pub(super) fn write(&mut self, frame: &Value) {
        if self.failed.is_some() {
            return;
        }
        if let Err(cause) = send(&mut *self.out, frame, &self.faults) {
            self.failed = Some(cause);
            // The client can no longer read a reply: it is gone, so every live
            // session stops rather than running to its bound (larry#338).
            abandon_all(self.book);
        }
    }

    /// The prompt's reply, or the write fault that ended its stream.
    pub(super) fn close(self, reply: Value) -> io::Result<Value> {
        match self.failed {
            Some(cause) => Err(cause),
            None => Ok(reply),
        }
    }
}

impl<W: Write> Observer for Updates<'_, W> {
    /// Asks the client; only its allow runs the step (larry#507).
    fn approve(&mut self, step: usize, command: &str) -> Approval {
        self.permit_step(step, command)
    }

    fn diff(&mut self, text: &str) {
        text.clone_into(&mut self.change);
    }

    /// Asks the client; only its allow applies the change.
    fn review(&mut self, summary: &[String]) -> Handoff {
        self.permit_change(summary)
    }

    fn started(&mut self, step: usize, command: &str) {
        self.update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": self.call_id(step),
            "title": title(command),
            "kind": "execute",
            "status": "in_progress",
            "rawInput": { "command": command }
        }));
    }

    fn finished(&mut self, step: usize, observation: &str, passed: bool) {
        let status = if passed { "completed" } else { "failed" };
        self.update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": self.call_id(step),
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

    /// The model's text as it writes it (larry#508): a thought, since the reply is judged
    /// only once whole, and the summary still arrives as the agent's message.
    fn drafted(&mut self, text: &str) {
        self.update(&json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": text }
        }));
    }

    /// What became of a confined session's change.
    fn handed(&mut self, line: &str, _applied: bool) {
        self.message(line);
    }

    /// A torn book stops every prompt (larry#960).
    fn cancelled(&self) -> bool {
        match locked(self.book) {
            Ok(book) => book
                .get(self.session)
                .is_some_and(|entry| entry.stops(self.prompt_no)),
            Err(Torn {}) => true,
        }
    }
}
