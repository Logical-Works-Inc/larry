//! The thread that runs one task's terminal session for the frame (larry#239).
//!
//! `executor::run_session` is synchronous and owns its model calls and its
//! commands; the frame must keep painting while it runs. One thread per task
//! runs it with a [`Relay`] observer. Every event crosses a bounded channel of
//! [`EVENTS`]: a full channel blocks the session, never grows. Before each
//! command the relay asks the person and waits on a channel of one for the
//! answer; a frame that is gone answers by dropping it, and a dropped answer is
//! a decline, so nothing runs unless a person said yes (OWASP ASVS 4.0.3 §4.1.3,
//! deny by default). The thread is owned: [`Worker`] cancels and joins it on
//! drop, so no session outlives the frame that started it. A thread that panics
//! sends no `Ended`, so the read that finds its channel closed joins it and
//! ends the task as [`Ended::Failed`] naming the panic (larry#412).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use lgwks_std::json::Value;
use lgwks_std::json::{Deserialize, Serialize};

use crate::executor::{
    Approval, ExecError, Handoff, Isolation, Observer, Report, SessionDoor, Settings, Stop,
    StreamCallback, run_init, run_session,
};

/// Events one session may have in flight to the frame.
pub(crate) const EVENTS: usize = 64;
/// Hex characters of the report's digest the receipt shows.
const DIGEST_CHARS: usize = 12;

/// The person's answer to one command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Run it.
    Run,
    /// Run it and every later command of this Larry run without asking.
    Always,
    /// Do not run it; the model is told.
    Decline,
}

/// How a task ended, as the frame shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The model said it was done.
    Done,
    /// The session ran its 256 commands.
    StepBound,
    /// The gate, the gateway or the replies refused; the last message says why.
    Refused,
    /// The person interrupted it.
    Interrupted,
    /// Larry could not run the session: the state directory, the ledger, a route.
    Failed(String),
}

/// What the sealed report says, as the artifact pane shows it (larry#244).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(crate) struct Receipt {
    /// The first [`DIGEST_CHARS`] hex characters of the BLAKE3 digest of the report's bytes.
    pub(crate) digest: String,
    /// Whether the receipt's verdict is accepted.
    pub(crate) accepted: bool,
    /// Commands that ran.
    pub(crate) commands: usize,
    /// Commands the person declined.
    pub(crate) declined: usize,
    /// Commands the person interrupted.
    pub(crate) interrupted: usize,
    /// What became of the change: `applied`, `discarded`, `failed` or `none`.
    pub(crate) handoff: String,
}

/// The receipt of a sealed report body: its verdict, its bytes' digest and the session's counts.
/// A report the gate denied holds no `session`, so nothing ran: its counts are 0 and its
/// hand-off is `none`.
pub(crate) fn receipt_from(body: &Value, accepted: bool, bytes: &[u8]) -> Receipt {
    let session = body.get("session");
    let count = |name: &str| {
        let Some(reported) = session
            .and_then(|report| report.get(name))
            .and_then(Value::as_u64)
        else {
            return 0;
        };
        // A count past `usize` saturates at its ceiling; reporting 0 would read as no
        // commands at all (larry#343).
        match usize::try_from(reported) {
            Ok(number) => number,
            Err(_) => usize::MAX,
        }
    };
    let mut hasher = lgwks_std::hash::Hasher::new();
    hasher.update(bytes);
    let handoff = match session
        .and_then(|report| report.get("handoff"))
        .and_then(Value::as_str)
    {
        Some(name) => name.to_owned(),
        None => String::from("none"),
    };
    Receipt {
        digest: hasher
            .finalize()
            .to_hex()
            .chars()
            .take(DIGEST_CHARS)
            .collect(),
        accepted,
        commands: count("commands"),
        declined: count("declined"),
        interrupted: count("interrupted"),
        handoff,
    }
}

/// What the session tells the frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// The model asks to run `command`; the frame answers with [`Worker::decide`].
    Ask(String),
    /// `command` started.
    Started(String),
    /// A bounded live-output chunk from the running command.
    Stream(String),
    /// The number of live-output chunks dropped when the event channel was full.
    StreamDropped(usize),
    /// The running command ended: what the model was shown, and whether it exited 0.
    Finished {
        /// The observation.
        observation: String,
        /// Exit 0, no timeout.
        passed: bool,
    },
    /// A message for the person: the summary, or why the session stopped.
    Said(String),
    /// A secondary fault: told beside the task's outcome, never in its place (larry#515,
    /// larry#814).
    Fault(String),
    /// A piece of the text the model is writing (larry#508).
    Draft(String),
    /// The session ended with this change in its copy of the folder; the frame answers
    /// with [`Worker::decide`]: [`Decision::Run`] applies it, anything else discards it.
    Review(Vec<String>),
    /// What became of that change, and whether it is now in the person's folder.
    Handed {
        /// The one line that says so.
        line: String,
        /// Whether the folder changed.
        applied: bool,
    },
    /// The change as a unified diff (at most 1 MiB), sent once before its [`Event::Review`]
    /// so the artifact pane shows it while the person decides (larry#244).
    Diff(String),
    /// The sealed report's receipt, sent once after the session's last command, before
    /// [`Event::Ended`] (larry#244).
    Receipt(Receipt),
    /// The session ended; nothing follows.
    Ended(Ended),
}

/// The observer the session reports to, on the worker thread.
pub(super) struct Relay {
    /// Where events go.
    events: SyncSender<Event>,
    /// Where the person's answers come from.
    decisions: Receiver<Decision>,
    /// Set by the frame to stop the session.
    cancel: Arc<AtomicBool>,
    /// Chunks rejected by the bounded worker event channel for the current command.
    stream_dropped: Arc<AtomicUsize>,
    /// Whether the person said to stop asking.
    always: bool,
}

impl Relay {
    /// Sends `event`; a frame that is gone cancels the session.
    fn send(&self, event: Event) {
        if self.events.send(event).is_err() {
            self.cancel.store(true, Ordering::Release);
        }
    }

    /// `settings` whose secondary faults reach this frame as messages, so none is written
    /// over the screen; a frame that is full or gone leaves them on standard error
    /// (larry#515). Never blocks: a fault can be told from a drop.
    fn host(&self, settings: Settings) -> Settings {
        let events = self.events.clone();
        settings.hosted_by(move |event| {
            events
                .try_send(Event::Fault(event.fault.to_string()))
                .is_ok()
        })
    }
}

impl Observer for Relay {
    fn approve(&mut self, _step: usize, command: &str) -> Approval {
        if self.cancelled() {
            return Approval::Decline;
        }
        if self.always {
            return Approval::Run;
        }
        self.send(Event::Ask(command.to_owned()));
        match self.decisions.recv() {
            Ok(Decision::Run) => Approval::Run,
            Ok(Decision::Always) => {
                self.always = true;
                Approval::Run
            }
            Ok(Decision::Decline) | Err(_) => Approval::Decline,
        }
    }

    fn started(&mut self, _step: usize, command: &str) {
        self.send(Event::Started(command.to_owned()));
    }

    fn stream_callback(&mut self) -> Option<StreamCallback> {
        self.stream_dropped.store(0, Ordering::Release);
        let events = self.events.clone();
        let cancel = Arc::clone(&self.cancel);
        let dropped = Arc::clone(&self.stream_dropped);
        Some(Arc::new(move |chunk| {
            let text = String::from_utf8_lossy(chunk).into_owned();
            match events.try_send(Event::Stream(text)) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => {
                    cancel.store(true, Ordering::Release);
                }
            }
        }))
    }

    fn stream_dropped(&mut self) {
        let dropped = self.stream_dropped.swap(0, Ordering::Acquire);
        if dropped > 0 {
            self.send(Event::StreamDropped(dropped));
        }
    }

    fn finished(&mut self, _step: usize, observation: &str, passed: bool) {
        self.send(Event::Finished {
            observation: observation.to_owned(),
            passed,
        });
    }

    fn message(&mut self, text: &str) {
        self.send(Event::Said(text.to_owned()));
    }

    /// Never blocks the model call: a full frame sheds the piece, a gone one cancels.
    fn drafted(&mut self, text: &str) {
        if let Err(TrySendError::Disconnected(_)) =
            self.events.try_send(Event::Draft(text.to_owned()))
        {
            self.cancel.store(true, Ordering::Release);
        }
    }

    /// Always asks, even after "always": a change to the person's own folder is never
    /// standing consent. Only [`Decision::Run`] applies; a cancel, "no", a closed frame
    /// and every other answer discard.
    fn review(&mut self, summary: &[String]) -> Handoff {
        if self.cancelled() {
            return Handoff::Discard;
        }
        self.send(Event::Review(summary.to_vec()));
        match self.decisions.recv() {
            Ok(Decision::Run) => Handoff::Apply,
            Ok(Decision::Always | Decision::Decline) | Err(_) => Handoff::Discard,
        }
    }

    fn handed(&mut self, line: &str, applied: bool) {
        self.send(Event::Handed {
            line: line.to_owned(),
            applied,
        });
    }

    fn diff(&mut self, text: &str) {
        self.send(Event::Diff(text.to_owned()));
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

/// The receipt of `report`, read through its public accessors.
fn receipt_of(report: &Report) -> Receipt {
    receipt_from(report.json(), report.accepted(), report.bytes())
}

/// What a finished session becomes for the frame.
fn ended(outcome: Result<Stop, ExecError>) -> Ended {
    match outcome {
        Ok(Stop::EndTurn) => Ended::Done,
        Ok(Stop::MaxTurnRequests) => Ended::StepBound,
        Ok(Stop::Refusal(_)) => Ended::Refused,
        Ok(Stop::Cancelled) => Ended::Interrupted,
        Err(cause) => Ended::Failed(cause.to_string()),
    }
}

/// How long a quit waits for the session to end before it leaves it to the process exit
/// (larry#522, ADR 0157). A cancel reaches a running command and a model call within one 25 ms
/// poll, so a session still running past this is held in a call no cancel reaches.
const QUIT_BOUND: Duration = Duration::from_secs(5);

/// One running task: its events, its answer channel, its cancel flag and its thread.
#[derive(Debug)]
pub(crate) struct Worker {
    /// Events from the session; `None` once dropped.
    events: Option<Receiver<Event>>,
    /// Answers to the session; `None` once dropped.
    decisions: Option<SyncSender<Decision>>,
    /// Stops the session's running command and model call, and every later one.
    cancel: Arc<AtomicBool>,
    /// Closed once the thread returns or unwinds: what a bounded wait hears.
    ending: Receiver<()>,
    /// The thread, joined on drop once it ended.
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    /// Starts the session on `instruction` in `cwd` under `isolation`; `always` carries
    /// the person's "don't ask again" from an earlier task of this run.
    pub(crate) fn spawn(
        instruction: String,
        cwd: PathBuf,
        settings: Settings,
        isolation: Isolation,
        always: bool,
    ) -> std::io::Result<Self> {
        Self::start(always, move |relay| {
            let settings = relay.host(settings);
            match run_session(
                &instruction,
                &cwd,
                &settings,
                isolation,
                relay,
                SessionDoor::Tenant,
            ) {
                Ok(done) => {
                    relay.send(Event::Receipt(receipt_of(&done.report)));
                    Ok(done.stop)
                }
                Err(cause) => Err(cause),
            }
        })
    }

    /// Starts `/init` in `cwd` (larry#684): its one question is the review of its diff.
    pub(crate) fn init(cwd: PathBuf, settings: Settings) -> std::io::Result<Self> {
        Self::start(false, move |relay| {
            let settings = relay.host(settings);
            run_init(&cwd, &settings, relay).map(|done| {
                relay.send(Event::Receipt(receipt_of(&done.report)));
                done.stop
            })
        })
    }

    /// Runs `job` on the session thread with its relay; the job's outcome is the last event.
    /// `spawn` and `init` are its production callers; the worker sims give it a job that breaks.
    pub(super) fn start<F>(always: bool, job: F) -> std::io::Result<Self>
    where
        F: FnOnce(&mut Relay) -> Result<Stop, ExecError> + Send + 'static,
    {
        let (event_tx, events) = sync_channel(EVENTS);
        let (decisions, decision_rx) = sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let relay = Relay {
            events: event_tx,
            decisions: decision_rx,
            cancel: Arc::clone(&cancel),
            stream_dropped: Arc::new(AtomicUsize::new(0)),
            always,
        };
        let (running, ending) = sync_channel::<()>(0);
        let thread = std::thread::Builder::new()
            .name(String::from("larry-session"))
            .spawn(move || {
                // Declared first, so an unwind drops it last.
                let held = running;
                let mut relay = relay;
                let outcome = job(&mut relay);
                relay.send(Event::Ended(ended(outcome)));
                drop(held);
            })?;
        Ok(Self {
            events: Some(events),
            decisions: Some(decisions),
            cancel,
            ending,
            thread: Some(thread),
        })
    }

    /// The next event, if one is waiting; the frame reads with it between paints.
    pub(crate) fn next(&mut self) -> Option<Event> {
        self.wait(Duration::ZERO)
    }

    /// The next event within `patience`. A session that ended sent [`Event::Ended`] last, so
    /// a closed channel after it reads as nothing. A channel that closed with no `Ended` is a
    /// thread that panicked: the read joins it and ends the task as [`Ended::Failed`] naming
    /// the panic, once (larry#412). The worker sims wait on it instead of sleeping.
    pub(crate) fn wait(&mut self, patience: Duration) -> Option<Event> {
        let got = self.events.as_ref()?.recv_timeout(patience);
        match got {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                self.events = None;
                self.thread
                    .take()
                    .and_then(panic_of)
                    .map(|why| Event::Ended(Ended::Failed(why)))
            }
        }
    }

    /// Stops and reaps the session at quit, waiting at most [`QUIT_BOUND`]: what went wrong, the
    /// panic it stopped on (larry#412) or that it was left still running (larry#522).
    pub(crate) fn finish(mut self) -> Option<String> {
        self.stop_within(QUIT_BOUND)
    }

    /// Cancels the session and joins it if it ends within `bound`, once: the thread is taken
    /// first, so a later stop (`drop` after `finish`) waits for nothing. A session still running
    /// at the bound is let go: the process is leaving, its exit ends the thread, and the next
    /// start recovers the run's journal (larry#75, ADR 0157).
    pub(super) fn stop_within(&mut self, bound: Duration) -> Option<String> {
        self.halt();
        let thread = self.thread.take()?;
        if self.ending.recv_timeout(bound) == Err(RecvTimeoutError::Timeout) {
            return Some(format!(
                "the session did not stop within {} s of quit; the next start recovers its journal",
                bound.as_secs()
            ));
        }
        panic_of(thread)
    }

    /// Cancels, then drops both channels so a session blocked on a send or on an answer
    /// wakes to a decline and ends.
    fn halt(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.decisions = None;
        self.events = None;
    }

    /// Answers the command the session asked about; a session that already
    /// ended has nobody to answer, which changes nothing.
    pub(crate) fn decide(&self, decision: Decision) {
        if let Some(decisions) = self.decisions.as_ref()
            && decisions.try_send(decision).is_err()
        {
            self.cancel.store(true, Ordering::Release);
        }
    }

    /// Stops the session before its next model call or command.
    pub(crate) fn interrupt(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// Joins an ended session's thread: the text its panic carried, if it panicked.
fn panic_of(thread: JoinHandle<()>) -> Option<String> {
    let payload = thread.join().err()?;
    Some(format!(
        "the session stopped on a panic: {}",
        crate::panic_text(&*payload)
    ))
}

impl Drop for Worker {
    fn drop(&mut self) {
        // `tui::run` finishes its worker on every return, so a thread still held here ended its
        // task or the frame is unwinding: that panic is the failure the process reports, and
        // std's panic hook named this session's panic as it happened. The wait is bounded too.
        self.stop_within(QUIT_BOUND);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::mpsc::{Receiver, sync_channel};

    use lgwks_std::json::json;

    use super::{Decision, EVENTS, Event, Handoff, Observer, Receipt, Relay, receipt_from};
    use crate::executor::Settings;
    use crate::faults::Fault;

    /// A secondary fault of the frame's session is a message in the frame; one the frame cannot
    /// take is not lost to it silently, the channel answers it was not taken and writes it to
    /// standard error (larry#515). Source: the TUI owns the terminal, so a stray write to it
    /// corrupts the screen (ADR 0169).
    #[test]
    fn a_secondary_fault_reaches_the_frame_as_a_message() -> Result<(), Box<dyn std::error::Error>>
    {
        let state = crate::executor::sim_tree::scratch("worker-fault")?;
        let (text, path) = (state.to_string_lossy().into_owned(), std::env::var("PATH")?);
        let key = crate::executor::sim_tree::key_file(&state)?
            .display()
            .to_string();
        let settings = Settings::from_env(move |name| match name {
            "LARRY_STATE_DIR" => Some(text.clone()),
            "PATH" => Some(path.clone()),
            "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
            _ => None,
        })?;
        let (relay, events) = relay(None, false, false);
        let hosted = relay.host(settings);
        hosted.faults().emit(Fault::TreeGone);
        assert_eq!(
            events.try_recv().ok(),
            Some(Event::Fault(Fault::TreeGone.to_string())),
            "the frame is told"
        );
        Ok(())
    }

    /// A relay whose person has `answer` waiting (`None`: the frame is gone), and its events.
    fn relay(answer: Option<Decision>, always: bool, cancelled: bool) -> (Relay, Receiver<Event>) {
        let (event_tx, events) = sync_channel(4);
        let (decision_tx, decisions) = sync_channel(1);
        if let Some(decision) = answer {
            assert!(decision_tx.try_send(decision).is_ok());
        }
        let relay = Relay {
            events: event_tx,
            decisions,
            cancel: Arc::new(AtomicBool::new(cancelled)),
            stream_dropped: Arc::new(AtomicUsize::new(0)),
            always,
        };
        (relay, events)
    }

    /// A draft never blocks the model call (larry#508): a full frame sheds it and the session
    /// goes on; a frame that is gone cancels the session, so no call streams to nobody.
    /// Source: a bounded channel's `try_send` (CWE-400, no unbounded wait on a reader).
    #[test]
    fn a_draft_to_a_gone_frame_cancels_and_a_full_one_sheds() {
        let (mut full, events) = relay(None, false, false);
        for at in 0..8 {
            full.drafted(&format!("piece {at}"));
        }
        assert!(
            !full.cancelled(),
            "a full frame sheds a draft, never cancels"
        );
        assert_eq!(events.try_iter().count(), 4, "the frame holds its bound");
        let (mut gone, events) = relay(None, false, false);
        drop(events);
        gone.drafted("piece");
        assert!(gone.cancelled(), "a frame that is gone cancels the session");
    }

    /// Live output uses the worker's 64-event bound without blocking its command: the 65th
    /// callback chunk is shed and one typed event reports the exact count.
    #[test]
    fn sim_worker_stream_bound_counts_shed_chunks() -> Result<(), Box<dyn std::error::Error>> {
        let (event_tx, events) = sync_channel(EVENTS);
        let (_decision_tx, decisions) = sync_channel(1);
        let mut relay = Relay {
            events: event_tx,
            decisions,
            cancel: Arc::new(AtomicBool::new(false)),
            stream_dropped: Arc::new(AtomicUsize::new(0)),
            always: false,
        };
        let callback = relay
            .stream_callback()
            .ok_or("the TUI relay owns a stream callback")?;
        for _ in 0..=EVENTS {
            callback(b"live\n");
        }
        for _ in 0..EVENTS {
            assert!(matches!(events.recv(), Ok(Event::Stream(_))));
        }
        relay.stream_dropped();
        assert_eq!(events.recv().ok(), Some(Event::StreamDropped(1)));
        Ok(())
    }

    /// A command with no dropped chunks sends no drop event: the frame only learns a count
    /// when a chunk was actually shed.
    #[test]
    fn sim_worker_no_drop_sends_no_event() {
        let (mut relay, events) = relay(None, false, false);
        relay.stream_dropped();
        assert!(events.try_recv().is_err(), "no shed chunk, no event");
    }

    /// Only an explicit yes applies a change to the person's folder: "always", "no", a gone
    /// frame and a cancel each discard, and a standing "always" never skips the question.
    #[test]
    fn sim_tui_worker_review_applies_only_on_run() {
        let cases = [
            (Some(Decision::Run), false, false, Handoff::Apply, true),
            (Some(Decision::Run), true, false, Handoff::Apply, true),
            (Some(Decision::Always), false, false, Handoff::Discard, true),
            (
                Some(Decision::Decline),
                false,
                false,
                Handoff::Discard,
                true,
            ),
            (None, false, false, Handoff::Discard, true),
            (Some(Decision::Run), false, true, Handoff::Discard, false),
        ];
        for (answer, always, cancelled, want, asked) in cases {
            let (mut relay, events) = relay(answer, always, cancelled);
            let summary = vec![String::from("1 file changed, +1 -0")];
            assert_eq!(
                relay.review(&summary),
                want,
                "{answer:?} always {always} cancelled {cancelled}"
            );
            let sent = events.try_recv();
            assert_eq!(
                sent.is_ok(),
                asked,
                "{answer:?}: the question was or was not sent"
            );
            if let Ok(event) = sent {
                assert_eq!(event, Event::Review(summary));
            }
        }
    }

    /// The receipt of a sealed body: each count and the hand-off name are read from where the
    /// session writes them, a body with no `session` (a denied run) reads as nothing ran, a
    /// member of the wrong type reads as 0, and the digest is the BLAKE3 prefix of the bytes.
    #[test]
    fn receipt_of_reads_each_member_and_names_a_missing_one() {
        let body = json!({
            "session": {
                "commands": 3, "declined": 1, "interrupted": 2, "handoff": "applied"
            }
        });
        let receipt = receipt_from(&body, true, b"sealed bytes");
        let mut reference = lgwks_std::hash::Hasher::new();
        reference.update(b"sealed bytes");
        let full = reference.finalize().to_hex();
        assert_eq!(receipt.digest.len(), 12);
        assert!(
            full.starts_with(&receipt.digest),
            "{full} {}",
            receipt.digest
        );
        assert_eq!(
            (
                receipt.accepted,
                receipt.commands,
                receipt.declined,
                receipt.interrupted,
                receipt.handoff.as_str()
            ),
            (true, 3, 1, 2, "applied")
        );
        let other = receipt_from(&body, true, b"sealed bytez");
        assert_ne!(other.digest, receipt.digest, "one byte changes the digest");
        let denied = receipt_from(&json!({"denied": ["gate: no"]}), false, b"");
        assert_eq!(
            denied,
            Receipt {
                digest: denied.digest.clone(),
                accepted: false,
                commands: 0,
                declined: 0,
                interrupted: 0,
                handoff: String::from("none"),
            }
        );
        for wrong in [json!("7"), json!(-1), json!(1.5), json!(null), json!([1])] {
            let body = json!({"session": {"commands": wrong, "handoff": 4}});
            let read = receipt_from(&body, true, b"x");
            assert_eq!((read.commands, read.handoff.as_str()), (0, "none"));
        }
    }

    /// A count past `usize` saturates at its ceiling; it never reads as zero, which would
    /// say no command ran (larry#343).
    #[test]
    fn a_count_past_usize_saturates() {
        let body = json!({"session": {"commands": u64::MAX, "declined": 2}});
        let receipt = receipt_from(&body, true, b"");
        assert_eq!(receipt.commands, usize::MAX, "the count saturates");
        assert_eq!(receipt.declined, 2, "a count within usize is its own");
    }

    /// Both artifacts cross the observer contract whole: the diff the island offers arrives as
    /// one `Event::Diff` carrying every byte, empty and past a megabyte alike, and nothing else.
    #[test]
    fn sim_tui_worker_receipt_and_diff_cross_the_observer_contract() {
        for len in [0_usize, 1, 4096, 1_048_576] {
            let text = "+x\n".repeat(len.checked_div(3).into_iter().sum());
            let (mut relay, events) = relay(None, false, false);
            relay.diff(&text);
            assert_eq!(events.try_recv().ok(), Some(Event::Diff(text)), "{len}");
            assert!(events.try_recv().is_err(), "{len}: exactly one event");
        }
    }

    /// The hand-off line reaches the frame whole, with whether the folder changed.
    #[test]
    fn sim_tui_worker_handed_reaches_the_frame() {
        let (mut relay, events) = relay(None, false, false);
        relay.handed("applied to your folder", true);
        assert_eq!(
            events.try_recv().ok(),
            Some(Event::Handed {
                line: String::from("applied to your folder"),
                applied: true
            })
        );
    }
}
