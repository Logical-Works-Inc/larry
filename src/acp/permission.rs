//! The permission ask of `larry acp` (larry#507, ADR 0159): every step a model
//! takes, and the change a confined session made, is put to the client before it
//! happens.
//!
//! Source: the Agent Client Protocol v1 `session/request_permission` (params
//! `sessionId`, `toolCall`, `options` of kind `allow_once`, `allow_always` or
//! `reject_once`; outcome `selected` naming an option, or `cancelled`) and its
//! prompt-turn rule that a client sending `session/cancel` answers `cancelled`.
//!
//! Only a well-formed `selected` answer naming an offered allow option runs
//! anything. A reject declines the step. `cancelled`, or a `session/cancel`,
//! cancels the prompt. An error, an unreadable answer or none within the bound
//! ends the prompt as a refusal.

use std::io::{self, Write};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::Duration;

use lgwks_macros::Error;
use lgwks_std::json::{Map, Value, json};

use super::updates::{Updates, title};
use super::{Torn, locked};
use crate::executor::{Approval, Handoff, MAX_TIMEOUT_MS, Observer};
use crate::mcp::wire;

/// The variable naming how long an ask waits for the client's answer.
pub(super) const WAIT_ENV: &str = "LARRY_ACP_PERMISSION_MS";

/// How long an ask waits when [`WAIT_ENV`] is unset: ten minutes, the bound a
/// command itself runs under.
pub(super) const DEFAULT_WAIT: Duration = Duration::from_secs(600);

/// [`WAIT_ENV`] does not name a bound.
#[derive(Debug, Error)]
#[error(
    "LARRY_ACP_PERMISSION_MS must be a number of milliseconds from 1 to 86400000, not {value:?}"
)]
struct BadWait {
    /// What it was set to.
    value: String,
}

/// The wait `read` yields.
///
/// # Errors
///
/// [`WAIT_ENV`] is set to something other than 1 to [`MAX_TIMEOUT_MS`].
pub(super) fn wait(read: &impl Fn(&str) -> Option<String>) -> io::Result<Duration> {
    let Some(value) = read(WAIT_ENV) else {
        return Ok(DEFAULT_WAIT);
    };
    match value.parse::<u64>() {
        Ok(millis) if (1..=MAX_TIMEOUT_MS).contains(&millis) => Ok(Duration::from_millis(millis)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            BadWait { value },
        )),
    }
}

/// The one ask a running prompt waits on.
#[derive(Debug)]
pub(super) struct Waiting {
    /// The request's id.
    pub(super) request: String,
    /// The prompt that asked: a cancel of another prompt leaves it waiting.
    pub(super) prompt_no: u64,
    /// Where the reader puts the response. Dropping it cancels the wait.
    pub(super) answer: SyncSender<Map>,
}

/// What the client's well-formed answer said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Allow this one.
    Once,
    /// Allow every step of this prompt.
    Always,
    /// Do not.
    Reject,
    /// The prompt is cancelled.
    Cancelled,
}

/// Why an ask got no usable answer. Its text is the refusal the client is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
enum Unanswered {
    /// Nothing arrived within the bound.
    #[error("client: no answer to session/request_permission within {0} ms, so nothing ran")]
    Silent(u128),
    /// The client answered with a JSON-RPC error.
    #[error("client: session/request_permission was answered with error {0}, so nothing ran")]
    Refused(i64),
    /// The response is not a permission outcome naming an offered option.
    #[error("client: the answer to session/request_permission is malformed, so nothing ran")]
    Malformed,
}

/// One permission option offered to the client.
struct Choice {
    /// Its `optionId`.
    id: &'static str,
    /// Its label.
    name: &'static str,
    /// Its ACP kind.
    kind: &'static str,
    /// What selecting it means.
    verdict: Verdict,
}

/// Allow this one. It is listed first: a client with no person to ask takes the
/// first allow option, and that must be the narrowest.
const ONCE: Choice = Choice {
    id: "allow-once",
    name: "Allow once",
    kind: "allow_once",
    verdict: Verdict::Once,
};

/// Do not.
const REJECT: Choice = Choice {
    id: "reject",
    name: "Reject",
    kind: "reject_once",
    verdict: Verdict::Reject,
};

/// The options for a step the model asks to take.
const STEP: &[Choice] = &[
    ONCE,
    Choice {
        id: "allow-always",
        name: "Allow every step of this prompt",
        kind: "allow_always",
        verdict: Verdict::Always,
    },
    REJECT,
];

/// The options for the change to the folder. A change is never standing consent,
/// so there is no "always".
const CHANGE: &[Choice] = &[ONCE, REJECT];

/// The verdict `response` carries, when it names one of `offered`.
fn verdict(response: &Map, offered: &[Choice]) -> Result<Verdict, Unanswered> {
    if let Some(error) = response.get("error") {
        return Err(match error.get("code").and_then(Value::as_i64) {
            Some(code) => Unanswered::Refused(code),
            None => Unanswered::Malformed,
        });
    }
    let Some(outcome) = response
        .get("result")
        .and_then(|result| result.get("outcome"))
    else {
        return Err(Unanswered::Malformed);
    };
    match outcome.get("outcome").and_then(Value::as_str) {
        Some("cancelled") => Ok(Verdict::Cancelled),
        Some("selected") => outcome
            .get("optionId")
            .and_then(Value::as_str)
            .and_then(|id| offered.iter().find(|choice| choice.id == id))
            .map(|choice| choice.verdict)
            .ok_or(Unanswered::Malformed),
        _ => Err(Unanswered::Malformed),
    }
}

impl<W: Write> Updates<'_, W> {
    /// Asks whether step `step`, which `command` describes whole, may run.
    pub(super) fn permit_step(&mut self, step: usize, command: &str) -> Approval {
        if self.cancelled() {
            return Approval::Decline;
        }
        if self.always {
            return Approval::Run;
        }
        let call = json!({
            "toolCallId": self.call_id(step),
            "title": title(command),
            "kind": "execute",
            "status": "pending",
            "rawInput": { "command": command },
            "content": [{ "type": "content", "content": { "type": "text", "text": command } }]
        });
        match self.ask(&call, STEP) {
            Ok(Verdict::Once) => Approval::Run,
            Ok(Verdict::Always) => {
                self.always = true;
                Approval::Run
            }
            Ok(Verdict::Reject) => {
                self.rejected = self.rejected.saturating_add(1);
                Approval::Decline
            }
            Ok(Verdict::Cancelled) => {
                self.cancel_prompt();
                Approval::Decline
            }
            Err(cause) => Approval::Halt(cause.to_string()),
        }
    }

    /// Asks whether the change `summary` names, whose diff was kept by
    /// [`Observer::diff`], may be applied to the folder.
    pub(super) fn permit_change(&mut self, summary: &[String]) -> Handoff {
        if self.cancelled() {
            return Handoff::Discard;
        }
        let text = format!("{}\n\n{}", summary.join("\n"), self.change);
        let call = json!({
            "toolCallId": "larry-apply",
            "title": "apply this change to your folder",
            "kind": "edit",
            "status": "pending",
            "content": [{ "type": "content", "content": { "type": "text", "text": text } }]
        });
        match self.ask(&call, CHANGE) {
            Ok(Verdict::Once) => Handoff::Apply,
            Ok(Verdict::Cancelled) => {
                self.cancel_prompt();
                Handoff::Discard
            }
            Ok(Verdict::Reject | Verdict::Always) => Handoff::Discard,
            Err(cause) => {
                self.message(&cause.to_string());
                Handoff::Discard
            }
        }
    }

    /// Records that the client cancelled this prompt.
    fn cancel_prompt(&mut self) {
        // A torn book stopped every prompt as it refused (larry#960).
        if let Ok(mut book) = locked(self.book)
            && let Some(entry) = book.get_mut(self.session)
        {
            entry.cancelled.insert(self.prompt_no);
        }
    }

    /// Sends one `session/request_permission` for `call` and waits for its
    /// answer. A prompt that is stopped, before or during the wait, answers
    /// [`Verdict::Cancelled`].
    fn ask(&mut self, call: &Value, offered: &[Choice]) -> Result<Verdict, Unanswered> {
        *self.requests = self.requests.saturating_add(1);
        let request = format!("larry-permission-{}", self.requests);
        let (answer, answered) = sync_channel(1);
        // A torn book takes no wait: every prompt stopped as it refused (larry#960).
        match locked(self.book)
            .as_deref_mut()
            .map(|book| book.get_mut(self.session))
        {
            Ok(Some(entry)) if !entry.stops(self.prompt_no) => {
                entry.waiting = Some(Waiting {
                    request: request.clone(),
                    prompt_no: self.prompt_no,
                    answer,
                });
            }
            Ok(Some(_) | None) | Err(&mut Torn {}) => return Ok(Verdict::Cancelled),
        }
        let options: Vec<Value> = offered
            .iter()
            .map(|choice| json!({"optionId": choice.id, "name": choice.name, "kind": choice.kind}))
            .collect();
        let params = json!({ "sessionId": self.session, "toolCall": call, "options": options });
        self.write(&wire::request(
            &json!(request),
            "session/request_permission",
            params,
        ));
        // A request that could not be written abandoned every session, which
        // dropped the sender: the wait ends at once.
        let received = answered.recv_timeout(self.wait);
        if let Ok(mut book) = locked(self.book)
            && let Some(entry) = book.get_mut(self.session)
        {
            entry.waiting = None;
        }
        match received {
            Ok(response) => verdict(&response, offered),
            Err(RecvTimeoutError::Timeout) => Err(Unanswered::Silent(self.wait.as_millis())),
            Err(RecvTimeoutError::Disconnected) => Ok(Verdict::Cancelled),
        }
    }
}
