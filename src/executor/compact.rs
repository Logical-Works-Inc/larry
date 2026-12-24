//! Auto-compaction of a terminal session's conversation (larry#235, ADR 0044).
//!
//! A session's conversation grows by one reply and one observation per step.
//! Before every model call the session encodes the request once. Past three
//! quarters of its window it compacts to half, with no model call and no
//! operator. First it clears the output of every observation but the last four:
//! the command and its exit status stay, so the model can run it again. Then it
//! folds the oldest steps into one record, one line per step, until the request
//! fits. The window starts at the route's request bound. A gateway that refuses
//! a request as past the model's context window shrinks it to the model's own
//! limit when the refusal names one, sized by the rate that refusal shows, and
//! to three quarters of the request otherwise (larry#236), so a model smaller
//! than its route says still finishes.
//!
//! The system turn and the task turn never change, so a provider's prefix cache
//! holds across every compaction, and the record turns change only when a
//! compaction runs. Nothing here reads a clock or a random source: every
//! decision is a byte length, so one seed replays one conversation.

use std::collections::VecDeque;

use lgwks_macros::Error;
use lgwks_std::json::{Value, json};

use super::command::clip;
use crate::model::{
    MAX_MESSAGES, Message, ModelClient, Request, Role, Tool, ToolCall, WindowRefusal,
};

/// Observations kept whole at the tail; older ones keep their status line only.
/// The newest reply's are all kept, however many calls it made.
const KEEP_OBSERVED: usize = 4;
/// Exchanges never folded: the newest stays whole, so the model sees its last step.
const KEEP_EXCHANGES: usize = 1;
/// Most exchanges of one step each kept unfolded.
const MAX_EXCHANGES: usize = 120;
/// Exchanges a fold past [`MAX_EXCHANGES`] leaves, so that fold runs once in 24
/// steps rather than on every step.
const LOW_EXCHANGES: usize = 96;
/// Most turns kept unfolded: a reply and each result that answered it is one
/// (ADR 0211).
const MAX_TURNS: usize = 2 * MAX_EXCHANGES;
/// Turns a fold past [`MAX_TURNS`] leaves.
const LOW_TURNS: usize = 2 * LOW_EXCHANGES;
/// Most lines the record keeps; older lines are counted, never kept.
const MAX_RECORD_LINES: usize = 64;
/// Bytes of a command or a refusal one record line keeps.
const RECORD_TEXT_BYTES: usize = 160;
/// Most changed files the pinned block names; older ones are counted (larry#272).
const MAX_PINNED_PATHS: usize = 32;
/// Most open failures the pinned block names, newest kept.
const MAX_OPEN_FAILURES: usize = 8;
/// Most times one session shrinks its window after a gateway refusal.
pub(super) const MAX_SHRINKS: usize = 8;
/// The JSON two turns add to a request around their text, rounded up:
/// `{"role":"assistant","content":""}`, its user twin and two commas. Only the
/// fold's estimate reads it; every decision re-measures the encoded request.
const TURN_FRAMING: usize = 64;
/// What the user turn after the record says.
const CONTINUE: &str =
    "Continue the task. Every step in that record ran; run a command again to see its output.";
/// What follows a cleared observation's status line.
const CLEARED: &str =
    " (its output was cleared by auto-compaction; run the command again to see it)";
/// What opens the note a refused reply gets.
const REFUSED: &str = "Your reply was refused: ";
/// What closes it.
const REFUSED_ASK: &str =
    ". Reply with exactly one JSON object: {\"command\": \"...\"} or {\"done\": \"...\"}.";
/// What closes it when the session offers tools.
const REFUSED_CALL: &str = ". Call a tool.";

const _: () = assert!(
    MAX_MESSAGES.checked_sub(4 + MAX_TURNS).is_some(),
    "the head, the record and every unfolded turn fit the client's message bound"
);
const _: () = assert!(
    matches!(MAX_TURNS.checked_sub(LOW_TURNS), Some(1..)),
    "a fold past the turn bound leaves fewer than the bound"
);

/// `parts` quarters of `whole`, rounded down.
const fn quarters(whole: usize, parts: usize) -> usize {
    whole.div_euclid(4).saturating_mul(parts)
}

/// Nine tenths of `bytes`: the room a next request keeps for its text encoded
/// denser than the refused request's (larry#236).
fn margin(bytes: usize) -> usize {
    bytes.saturating_sub(bytes.div_euclid(10))
}

/// The bytes `limit` tokens hold at the rate the refused request shows: `len`
/// bytes carried `counted` tokens, so the model's limit holds `len` times
/// `limit` over `counted` bytes, less the margin. `fallback` when a length does not
/// fit, so a hostile number falls back rather than wrapping.
fn sized(len: usize, counted: u64, limit: u64, fallback: usize) -> usize {
    if counted == 0 {
        return fallback;
    }
    let Ok(wide) = u64::try_from(len) else {
        return fallback;
    };
    let Some(bytes) = wide
        .checked_mul(limit)
        .and_then(|product| product.checked_div(counted))
    else {
        return fallback;
    };
    match usize::try_from(bytes) {
        Ok(fits) => margin(fits),
        Err(_too_wide) => fallback,
    }
}

/// The window one refusal leaves: the model's own limit when the gateway names
/// one, sized by the rate the refusal shows or, when it names only the limit,
/// at one byte a token; else three quarters of the refused request as before
/// (larry#236).
fn shrunk(len: usize, refused: WindowRefusal) -> usize {
    let Some(limit) = refused.limit else {
        return quarters(len, 3);
    };
    match refused.counted {
        Some(counted) if counted > 0 => sized(len, counted, limit, quarters(len, 3)),
        _ => match usize::try_from(limit) {
            Ok(tokens) => margin(tokens),
            Err(_too_wide) => quarters(len, 3),
        },
    }
}

/// The user turn that answered one reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Answer {
    /// A command ran.
    Observed {
        /// The step's number, from 0.
        step: usize,
        /// The command the reply asked for.
        command: String,
        /// The exit status line.
        status: String,
        /// Its streams as the model is shown them, `None` once compaction cleared them.
        output: Option<String>,
    },
    /// The reply was refused, and why, as the parser said it.
    Refused {
        /// The parser's reason.
        fault: String,
    },
}

impl Answer {
    /// The turn's text as the model is shown it now.
    pub(super) fn text(&self) -> String {
        match *self {
            Self::Observed {
                ref status,
                output: Some(ref output),
                ..
            } => format!("{status}\n{output}"),
            Self::Observed {
                ref status,
                output: None,
                ..
            } => format!("{status}{CLEARED}"),
            Self::Refused { ref fault } => format!("{REFUSED}{fault}{REFUSED_ASK}"),
        }
    }

    /// The length of [`Answer::text`], counted without building it.
    fn text_len(&self) -> usize {
        match *self {
            Self::Observed {
                ref status,
                output: Some(ref output),
                ..
            } => status.len().saturating_add(1).saturating_add(output.len()),
            Self::Observed {
                ref status,
                output: None,
                ..
            } => status.len().saturating_add(CLEARED.len()),
            Self::Refused { ref fault } => REFUSED
                .len()
                .saturating_add(fault.len())
                .saturating_add(REFUSED_ASK.len()),
        }
    }

    /// The one line the record keeps for this turn.
    fn record_line(&self) -> String {
        match *self {
            Self::Observed {
                step,
                ref command,
                ref status,
                ..
            } => format!("step {step}: {} -> {status}", one_line(command)),
            Self::Refused { ref fault } => format!("a reply was refused: {}", one_line(fault)),
        }
    }
}

/// `text` on one line, clipped to [`RECORD_TEXT_BYTES`] on a character boundary.
fn one_line(text: &str) -> String {
    let mut line = text.replace(['\n', '\r'], " ");
    if clip(&mut line, RECORD_TEXT_BYTES) {
        line.push_str(" ...");
    }
    line
}

/// Whether a command's status says it passed: `Some(true)` at exit status 0, `Some(false)`
/// at any other exit, a timeout or a signal, `None` for a step that is not a check (a read,
/// an edit, a person's interrupt).
fn check_passed(status: &str) -> Option<bool> {
    if let Some(rest) = status.strip_prefix("exit status ") {
        let code: String = rest.chars().take_while(char::is_ascii_digit).collect();
        return Some(code == "0");
    }
    (status.starts_with("timed out") || status.starts_with("ended by a signal")).then_some(false)
}

/// Facts compaction never drops (larry#272, ADR 0240): the files the session changed,
/// the last check that passed and the checks still failing. The goal is the task turn,
/// which never changes. Each list keeps its bound; the record turn carries the block.
#[derive(Debug, Default)]
struct Pins {
    /// Changed paths, oldest first, each once.
    changed: VecDeque<String>,
    /// Changed paths let go past [`MAX_PINNED_PATHS`].
    unlisted: usize,
    /// The record line of the last check that passed.
    passed: Option<String>,
    /// Each failing command and its record line, oldest first.
    failing: VecDeque<(String, String)>,
}

impl Pins {
    /// Notes what `answer` changes in the pinned facts.
    fn note(&mut self, answer: &Answer) {
        let Answer::Observed {
            ref command,
            ref status,
            ref output,
            ..
        } = *answer
        else {
            return;
        };
        match status.as_str() {
            "edited" => {
                if let Some(path) = command.strip_prefix("edit ") {
                    self.changed_path(path);
                }
            }
            "patched" => {
                let lines = output.iter().flat_map(|shown| shown.lines());
                for path in lines
                    .filter_map(|line| line.split_once(' '))
                    .map(|cut| cut.0)
                {
                    self.changed_path(path);
                }
            }
            _ => {
                let Some(passed) = check_passed(status) else {
                    return;
                };
                // A command's newest run is its only state: a pass closes its failure.
                self.failing.retain(|open| open.0 != *command);
                let line = one_line(&answer.record_line());
                if passed {
                    self.passed = Some(line);
                } else {
                    self.failing.push_back((command.clone(), line));
                    if self.failing.len() > MAX_OPEN_FAILURES {
                        self.failing.pop_front();
                    }
                }
            }
        }
    }

    /// Names `path` as changed, newest last.
    fn changed_path(&mut self, path: &str) {
        let path = one_line(path);
        self.changed.retain(|held| *held != path);
        self.changed.push_back(path);
        if self.changed.len() > MAX_PINNED_PATHS {
            self.changed.pop_front();
            self.unlisted = self.unlisted.saturating_add(1);
        }
    }

    /// The pinned block's text, `None` while nothing is pinned.
    fn text(&self) -> Option<String> {
        let mut lines = Vec::new();
        if !self.changed.is_empty() {
            let named = Vec::from(self.changed.clone()).join(", ");
            lines.push(match self.unlisted {
                0 => format!("files changed: {named}"),
                more => format!("files changed: {named} (and {more} more)"),
            });
        }
        if let Some(ref passed) = self.passed {
            lines.push(format!("last passing check: {passed}"));
        }
        for open in &self.failing {
            lines.push(format!("open failure: {}", open.1));
        }
        if lines.is_empty() {
            return None;
        }
        lines.insert(
            0,
            String::from("Pinned facts, kept through every compaction:"),
        );
        Some(lines.join("\n"))
    }
}

/// One model reply as the conversation keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Said {
    /// Its text.
    Text(String),
    /// Its calls of tools, each answered by one turn.
    Called(Vec<ToolCall>),
}

impl From<String> for Said {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl Said {
    /// The bytes of its own text the turn carries.
    fn len(&self) -> usize {
        match *self {
            Self::Text(ref text) => text.len(),
            Self::Called(ref calls) => calls.iter().fold(0, |bytes: usize, call| {
                bytes
                    .saturating_add(call.name.len())
                    .saturating_add(call.arguments.len())
            }),
        }
    }
}

/// One model reply and the turns that answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Exchange {
    /// The reply as the conversation keeps it.
    reply: Said,
    /// What answered it: one turn, or one for each call in order.
    answers: Vec<Answer>,
}

impl Exchange {
    /// The turns it adds to a request.
    fn turns(&self) -> usize {
        self.answers.len().saturating_add(1)
    }
}

/// The conversation as a checkpoint holds it (larry#886), a child so it reads the fields.
#[path = "compact_checkpoint.rs"]
mod checkpoint;

/// What auto-compaction did in one session; sealed in its report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Tally {
    /// Compactions run.
    pub(super) runs: usize,
    /// Observations whose output was cleared.
    pub(super) cleared: usize,
    /// Steps folded into the record.
    pub(super) folded: usize,
    /// Times a gateway refusal shrank the window.
    pub(super) shrinks: usize,
}

/// Why a conversation cannot be sent.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(super) enum Overflow {
    /// Compacted as far as it goes, the request is still over the window.
    #[error(
        "compacted as far as it goes, the request is {len} bytes, over the model's window of {window}"
    )]
    Irreducible {
        /// The request's encoded length, in bytes.
        len: usize,
        /// The window, in bytes.
        window: usize,
    },
    /// The gateway refused the window [`MAX_SHRINKS`] times.
    #[error("the gateway refused the model's window {} times", MAX_SHRINKS)]
    Shrinks,
}

/// A session's conversation and its auto-compaction.
#[derive(Debug)]
pub(super) struct Conversation {
    /// The system turn and the task turn, never changed.
    head: [Message; 2],
    /// One line per folded step still listed, oldest first; the folds it no
    /// longer lists are `tally.folded` less its length.
    record: VecDeque<String>,
    /// The exchanges not folded, oldest first.
    exchanges: VecDeque<Exchange>,
    /// The most bytes a request may carry.
    window: usize,
    /// The tools every request offers; none in the JSON protocol.
    tools: Vec<Tool>,
    /// What compaction did.
    tally: Tally,
    /// The facts no compaction drops (larry#272).
    pins: Pins,
}

impl Conversation {
    /// A conversation of `system` and `task` whose requests stay within `window` bytes.
    pub(super) fn new(system: &str, task: String, window: usize) -> Self {
        Self {
            head: [
                Message::new(Role::System, system),
                Message::new(Role::User, task),
            ],
            record: VecDeque::new(),
            exchanges: VecDeque::new(),
            window,
            tools: Vec::new(),
            tally: Tally::default(),
            pins: Pins::default(),
        }
    }

    /// The same conversation, every request offering `tools`.
    pub(super) fn offering(mut self, tools: Vec<Tool>) -> Self {
        self.tools = tools;
        self
    }

    /// Whether its requests offer tools.
    pub(super) fn offers_tools(&self) -> bool {
        !self.tools.is_empty()
    }

    /// Whether it can still turn to the JSON protocol: it offers tools and
    /// holds no exchange said in them.
    pub(super) fn may_drop_tools(&self) -> bool {
        self.offers_tools() && self.exchanges.is_empty()
    }

    /// Turns to the JSON protocol, whose standing instruction is `system`.
    pub(super) fn drop_tools(&mut self, system: &str) {
        self.tools.clear();
        let [ref mut first, _] = self.head;
        *first = Message::new(Role::System, system);
    }

    /// Appends `reply` and the turn that answered it.
    pub(super) fn push(&mut self, reply: impl Into<Said>, answer: Answer) {
        self.push_batch(reply, vec![answer]);
    }

    /// Appends `reply` and the turns that answered its calls, one for each in order.
    pub(super) fn push_batch(&mut self, reply: impl Into<Said>, answers: Vec<Answer>) {
        for answer in &answers {
            self.pins.note(answer);
        }
        self.exchanges.push_back(Exchange {
            reply: reply.into(),
            answers,
        });
    }

    /// The turns the unfolded exchanges add to a request.
    fn turns(&self) -> usize {
        self.exchanges.iter().fold(0, |turns: usize, exchange| {
            turns.saturating_add(exchange.turns())
        })
    }

    /// The next request as `client` encodes it now, streamed with its cache hints
    /// (larry#508): the bytes measured are the bytes sent.
    fn encoded(&self, client: &ModelClient) -> Request {
        client.encode_heard(&self.render(), &self.tools)
    }

    /// The report object for what compaction did.
    pub(super) fn json(&self) -> Value {
        json!({
            "runs": self.tally.runs,
            "cleared": self.tally.cleared,
            "folded": self.tally.folded,
            "shrinks": self.tally.shrinks,
            "window_bytes": self.window,
        })
    }

    /// The next request, encoded once, compacted first when it is past three
    /// quarters of the window or holds too many turns.
    ///
    /// # Errors
    ///
    /// [`Overflow::Irreducible`] when even the compacted request is over the window.
    pub(super) fn prepare(&mut self, client: &ModelClient) -> Result<Request, Overflow> {
        let mut request = self.encoded(client);
        if request.bytes() > quarters(self.window, 3) || self.turns() > MAX_TURNS {
            request = self.compact(client, quarters(self.window, 2));
        }
        if request.bytes() > self.window {
            return Err(Overflow::Irreducible {
                len: request.bytes(),
                window: self.window,
            });
        }
        Ok(request)
    }

    /// The gateway refused a request of `len` bytes as past the model's window:
    /// the window becomes [`shrunk`], unless it was already smaller.
    ///
    /// # Errors
    ///
    /// [`Overflow::Shrinks`] once the window has shrunk [`MAX_SHRINKS`] times.
    pub(super) fn shrink(&mut self, len: usize, refused: WindowRefusal) -> Result<(), Overflow> {
        if self.tally.shrinks >= MAX_SHRINKS {
            return Err(Overflow::Shrinks);
        }
        self.tally.shrinks = self.tally.shrinks.saturating_add(1);
        self.window = self.window.min(shrunk(len, refused));
        Ok(())
    }

    /// Compacts toward `target` bytes and returns the request it leaves: clears
    /// old output, folds the oldest exchanges, clears what output is left, then
    /// drops the oldest record lines, each stage only while still over.
    fn compact(&mut self, client: &ModelClient, target: usize) -> Request {
        self.tally.runs = self.tally.runs.saturating_add(1);
        let newest = match self.exchanges.back() {
            Some(last) => last.answers.len(),
            None => 0,
        };
        self.clear(KEEP_OBSERVED.max(newest));
        let mut request = self.encoded(client);
        // A pass re-measures what the last one left: the first fold also adds
        // the record turn, which its estimate cannot see. A pass that shortens
        // nothing ends the stage, and each stage has at most one pass per item.
        for _ in 0..self.exchanges.len() {
            let before = self.exchanges.len();
            self.fold(request.bytes().saturating_sub(target));
            if self.exchanges.len() == before {
                break;
            }
            request = self.encoded(client);
        }
        if request.bytes() > target {
            self.clear(0);
            request = self.encoded(client);
        }
        for _ in 0..self.record.len() {
            let before = self.record.len();
            self.forget(request.bytes().saturating_sub(target));
            if self.record.len() == before {
                break;
            }
            request = self.encoded(client);
        }
        request
    }

    /// Clears the output of every observation but the newest `keep`.
    fn clear(&mut self, keep: usize) {
        let mut kept = 0_usize;
        let answers = self
            .exchanges
            .iter_mut()
            .rev()
            .flat_map(|exchange| exchange.answers.iter_mut().rev());
        for answer in answers {
            if let Answer::Observed {
                output: ref mut output @ Some(_),
                ..
            } = *answer
            {
                if kept < keep {
                    kept = kept.saturating_add(1);
                } else {
                    *output = None;
                    self.tally.cleared = self.tally.cleared.saturating_add(1);
                }
            }
        }
    }

    /// Folds the oldest exchanges into the record, one line for each step, until
    /// their bytes cover `excess` and, past [`MAX_TURNS`], until at most
    /// [`LOW_TURNS`] remain.
    fn fold(&mut self, excess: usize) {
        let mut held = self.turns();
        let low = if held > MAX_TURNS {
            LOW_TURNS
        } else {
            MAX_TURNS
        };
        let mut saved = 0_usize;
        while self.exchanges.len() > KEEP_EXCHANGES && (saved < excess || held > low) {
            let Some(oldest) = self.exchanges.pop_front() else {
                break;
            };
            held = held.saturating_sub(oldest.turns());
            let mut spent = oldest.reply.len();
            for answer in &oldest.answers {
                let line = answer.record_line();
                spent = spent
                    .saturating_add(answer.text_len())
                    .saturating_add(TURN_FRAMING)
                    .saturating_sub(line.len());
                self.record.push_back(line);
                if self.record.len() > MAX_RECORD_LINES {
                    self.record.pop_front();
                }
                self.tally.folded = self.tally.folded.saturating_add(1);
            }
            saved = saved.saturating_add(spent);
        }
    }

    /// Drops the oldest record lines until their bytes cover `excess`; each stays
    /// counted in `tally.folded`.
    fn forget(&mut self, excess: usize) {
        let mut saved = 0_usize;
        while saved < excess {
            let Some(line) = self.record.pop_front() else {
                break;
            };
            saved = saved.saturating_add(line.len());
        }
    }

    /// The record turn's text.
    fn record_text(&self) -> String {
        let mut lines = vec![String::from(
            "Auto-compaction record of my earlier steps, oldest first:",
        )];
        let unlisted = self.tally.folded.saturating_sub(self.record.len());
        if unlisted > 0 {
            lines.push(format!("({unlisted} earlier steps are not listed)"));
        }
        lines.extend(self.record.iter().cloned());
        // The pinned block follows the lines, outside what the record bound drops.
        lines.extend(self.pins.text());
        lines.join("\n")
    }

    /// The conversation as the next request carries it.
    fn render(&self) -> Vec<Message> {
        let mut messages = Vec::with_capacity(
            self.exchanges
                .len()
                .saturating_mul(2)
                .saturating_add(self.head.len())
                .saturating_add(2),
        );
        messages.extend(self.head.iter().cloned());
        if self.tally.folded > 0 {
            messages.push(Message::new(Role::Assistant, self.record_text()));
            messages.push(Message::new(Role::User, CONTINUE));
        }
        for exchange in &self.exchanges {
            match exchange.reply {
                Said::Text(ref text) => {
                    messages.push(Message::new(Role::Assistant, text.clone()));
                    for answer in &exchange.answers {
                        messages.push(Message::new(Role::User, self.shown(answer)));
                    }
                }
                Said::Called(ref calls) => {
                    messages.push(Message::called(calls.clone()));
                    for (call, answer) in calls.iter().zip(&exchange.answers) {
                        messages.push(Message::answered(&call.id, self.shown(answer)));
                    }
                }
            }
        }
        messages
    }

    /// The text of the turn `answer` is sent back in: a refused reply is asked
    /// again in the protocol the session speaks.
    fn shown(&self, answer: &Answer) -> String {
        match *answer {
            Answer::Refused { ref fault } => {
                let ask = if self.offers_tools() {
                    REFUSED_CALL
                } else {
                    REFUSED_ASK
                };
                format!("{REFUSED}{fault}{ask}")
            }
            Answer::Observed { .. } => answer.text(),
        }
    }
}

#[cfg(test)]
#[path = "sim_compact.rs"]
mod sim;
#[cfg(test)]
#[path = "sim_refusal.rs"]
mod sim_refusal;
