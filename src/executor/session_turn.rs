//! A terminal session's turn loop (larry#93, larry#586, larry#606, larry#624):
//! one model reply after another, each a command, a read, an edit, a patch or
//! done, until the model says it is done. A route that takes function tools is
//! offered the steps as tools (ADR 0185), and one reply may call several, which
//! run in order (ADR 0203). Every step runs only after the person approves it.
//! Every command runs in its own process group under the executor's timeout and
//! is recorded in `results`, which the session's verdict reads; every read, edit
//! and patch is recorded in `changes`. The loop stops at the model's `done`, at
//! 256 steps, at three refused replies in a row, at a model refusal, or at a
//! cancellation.

use std::path::Path;

use lgwks_std::json::{Value, json};

use super::ExecError;
use super::Ledger;
use super::Settings;
use super::compact::{Answer, Conversation, Said};
use super::edit::{Edit, EditError, FileView, apply_edit, read_file};
use super::patch::{FileReceipt, Patch, Undo, apply_patch};
use super::redact::Redactor;
use super::rlimit::CommandLimits;
use super::run::{
    CommandResult, Place, RunHooks, SHOWN_HEAD_BYTES, SHOWN_TAIL_BYTES, clip, run_command,
};
use super::session::reply::{Heard, Member, Reply, ReplyFault, parse_heard, tools};
use super::session::{
    Approval, MAX_PATCH_REPLY_BYTES, MAX_REPLY_BYTES, OBSERVED_BYTES, Observer, Stop,
};
use crate::model::{Called, Completion, ModelClient, ModelError, Usage};

/// Most steps one session takes before it stops with `MaxTurnRequests`. The
/// conversation is bounded by compaction, not by this; it bounds the report, whose
/// records are at most 256 times 21 KiB (a record holds no file, edit or patch
/// text, and a patch names at most 16 files).
const MAX_STEPS: usize = 256;

/// Most replies in a row the session refuses before it stops.
const MAX_REFUSED: usize = 3;

/// The standing instruction of every session.
pub(super) const SYSTEM: &str = "You are Larry, a terminal agent. You work in the directory named below. Reply with exactly one JSON object and nothing else: {\"command\": \"<one shell command>\"} runs it with sh -c in that directory and shows you its exit status and output; {\"read\": \"<repo-relative path>\"} shows you that file and its digest; {\"edit\": {\"path\": \"<repo-relative path>\", \"old\": \"<text in the file>\", \"new\": \"<its replacement>\", \"expect_digest\": \"<the digest your last read or edit of the file showed>\"}} replaces the one place old matches, and is refused when the digest is stale or the match is missing or ambiguous; {\"patch\": {\"text\": \"<a patch from *** Begin Patch to *** End Patch with *** Add File: , *** Update File: (optional *** Move to: ) with @@ hunks, and *** Delete File: sections>\", \"expect_digests\": {\"<path you update or delete>\": \"<its digest>\"}}} changes up to 16 files, all or none; {\"done\": \"<one-line summary>\"} ends the task. Read a file before you edit it. Every command, read, edit and patch runs only after the person approves. Send one object per reply.";

/// The standing instruction of a session that offers its steps as tools.
pub(super) const SYSTEM_TOOLS: &str = "You are Larry, a terminal agent. You work in the directory named below. Call a tool in every reply: shell runs a command, read shows a file and its digest, edit and apply_patch change files, done ends the task. One reply may call up to 16 tools; they run in order. Read a file before you edit it. Every command, read, edit and patch runs only after the person approves.";

/// What a `done` that follows a declined or refused call of its reply is
/// answered, so the model reads that result before it ends the task.
const HELD_DONE: &str =
    "not run: an earlier call of this reply was declined or refused; read its result first";

/// What the model is shown for a command the person declined.
const DECLINED: &str = "not run: the person declined this command";

/// What the model is shown for a read the person declined.
const DECLINED_READ: &str = "not run: the person declined this read";

/// What the model is shown for an edit the person declined.
const DECLINED_EDIT: &str = "not run: the person declined this edit";

/// What the model is shown for a patch the person declined.
const DECLINED_PATCH: &str = "not run: the person declined this patch";

/// What the session's steps did, as the report records it.
#[derive(Default)]
pub(super) struct Tally {
    /// Each command's record, in order.
    pub(super) results: Vec<Value>,
    /// Each read's, edit's and patch's record, in order.
    pub(super) changes: Vec<Value>,
    /// Reads that ran, refused ones included.
    pub(super) reads: usize,
    /// Edits and patches that ran, refused ones included.
    pub(super) edits: usize,
    /// Steps the person declined; none of them ran.
    pub(super) declined: usize,
    /// Commands the person interrupted; each had its process group killed (larry#242).
    pub(super) interrupted: usize,
}

impl Tally {
    /// The number of the next step: every step that ran holds one record.
    fn step(&self) -> usize {
        self.results.len().saturating_add(self.changes.len())
    }
}

/// What one session's loop did.
pub(super) struct Steps {
    /// Why it stopped.
    pub(super) stop: Stop,
    /// The records and counts of its steps.
    pub(super) tally: Tally,
    /// Usage reported by each model completion, in order.
    pub(super) usage: Vec<Option<Usage>>,
    /// What compaction did.
    pub(super) compaction: Value,
    /// The protocol the session ended in: `tools` or `json`.
    pub(super) protocol: &'static str,
}

/// What one reply came to: what the model is shown for it, if anything, and the
/// stop that ends the session, if it ended.
type Outcome = (Option<Answer>, Option<Stop>);

/// One session's loop state.
pub(super) struct Turn<'a> {
    /// The model gateway.
    pub(super) client: &'a ModelClient,
    /// The executor's settings: the PATH and the command timeout.
    pub(super) settings: &'a Settings,
    /// The ledger every command group is recorded in.
    pub(super) ledger: &'a Ledger,
    /// What every command of the session may use: the tenant's row (larry#499).
    pub(super) limits: CommandLimits,
    /// The run's identity.
    pub(super) task_id: &'a str,
    /// The tenant every command group is recorded under (larry#781).
    pub(super) tenant: &'a str,
    /// Where every step happens: the directory itself, or its confined copy.
    pub(super) place: Place<'a>,
    /// What is kept from the model: every observation passes through it before
    /// it is cut or sent (larry#589).
    pub(super) redactor: Redactor,
    /// The route's prompt template, which leads the system turn when it names one.
    pub(super) template: Option<&'a str>,
    /// The skills the task turn carries ahead of the task, empty when none is on
    /// (larry#795); they are redacted like any file the model is shown.
    pub(super) skills: String,
    /// Who hears the session's progress.
    pub(super) observer: &'a mut dyn Observer,
}

/// The status line the model is shown for one clipped command result.
fn status(result: &CommandResult) -> String {
    let ended = match (result.timed_out(), result.interrupted(), result.exit_code()) {
        (false, false, Some(code)) => format!("exit status {code}"),
        (false, false, None) => String::from("ended by a signal"),
        (true, false, _) => String::from("timed out; its process group was killed"),
        (_, true, _) => String::from("interrupted by the person; its process group was killed"),
    };
    let passed = result.exceeded();
    let ended = if passed.is_empty() {
        ended
    } else {
        format!("{ended}; it passed its limit: {}", passed.join(", "))
    };
    if result.truncated() {
        let shown = SHOWN_HEAD_BYTES.saturating_add(SHOWN_TAIL_BYTES);
        format!("{ended} (a stream over {shown} bytes was cut in the middle)")
    } else {
        ended
    }
}

/// The streams the model is shown for one clipped command result, under its status.
fn streams(result: &CommandResult) -> String {
    format!("stdout:\n{}\nstderr:\n{}", result.stdout(), result.stderr())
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
fn heard(completion: &Completion) -> (Said, Result<Heard, ReplyFault>) {
    let content = completion.content();
    let parsed = parse_heard(content, completion.called());
    let said = match *completion.called() {
        // A patch the session took is kept whole, so the model sees what it
        // changed (ADR 0219).
        Called::Nothing => {
            let bound = if matches!(parsed, Ok(Heard::Step(Reply::Patch(_)))) {
                MAX_PATCH_REPLY_BYTES
            } else {
                MAX_REPLY_BYTES
            };
            Said::Text(kept_reply(content, bound))
        }
        Called::One(ref call) if parsed.is_ok() => Said::Called(vec![call.clone()]),
        Called::One(ref call) => Said::Text(kept_reply(
            &format!("(called {} with {})", call.name, call.arguments),
            MAX_REPLY_BYTES,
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

/// What the model is shown for a call of a batch that ran nothing, as step
/// `step`.
fn unrun(step: usize, command: &str, status: String) -> Answer {
    Answer::Observed {
        step,
        command: command.to_owned(),
        status,
        output: Some(String::new()),
    }
}

/// What the person approves for an edit: the path first, so a frontend's title
/// names it, then the digest and the two texts the yes covers.
fn proposal(edit: &Edit) -> String {
    format!(
        "edit {}\nat digest {}\n--- old\n{}\n+++ new\n{}",
        edit.path, edit.expect_digest, edit.old, edit.new
    )
}

/// What the person approves for a patch: its whole text, then the digest of
/// each file it changes or removes.
fn patch_proposal(patch: &Patch) -> String {
    let digests: String = patch
        .expect_digests
        .iter()
        .map(|(path, digest)| format!("\n{path} at digest {digest}"))
        .collect();
    format!("patch\n{}{digests}", patch.text.trim_end())
}

/// One file of a patch as the model is shown it.
fn receipt_line(receipt: &FileReceipt) -> String {
    let side = |digest: &Option<String>| match *digest {
        Some(ref digest) => digest.clone(),
        None => String::from("none"),
    };
    format!(
        "{} {} -> {}",
        receipt.path,
        side(&receipt.before_digest),
        side(&receipt.after_digest)
    )
}

/// What the model is shown for a file it read: the digest of the whole file,
/// then the file, redacted whole and then cut like a command's output when it is
/// long. The digest and length are the file's own, so an edit can name them.
fn render_view(view: &FileView, redactor: &Redactor) -> String {
    let head = format!("digest {} ({} bytes)", view.digest, view.text.len());
    let mut text = redactor.observed(&view.text);
    if clip(&mut text, OBSERVED_BYTES) {
        format!("{head}, only the first {OBSERVED_BYTES} bytes shown\n{text}")
    } else {
        format!("{head}\n{text}")
    }
}

impl Turn<'_> {
    /// The system turn: the route's template when it names one, then the
    /// standing instruction of the protocol.
    fn system(&self, offered: bool) -> String {
        let standing = if offered { SYSTEM_TOOLS } else { SYSTEM };
        match self.template {
            Some(template) => format!("{template}\n{standing}"),
            None => String::from(standing),
        }
    }

    /// Asks, runs and observes until a stop, and returns it with each step's
    /// record, what compaction did and what each completion cost.
    pub(super) fn run(&mut self, instruction: &str) -> Result<Steps, ExecError> {
        // The model works in `.`, wherever that is on this host, and the person's
        // words reach it with their keys masked (larry#589).
        let asked = self.redactor.masked(instruction);
        let skills = self.redactor.observed(&self.skills);
        let task = format!("Working directory: .\n\n{skills}Task:\n{asked}");
        let native = self.client.native_tools();
        let system = self.system(native);
        let mut conversation = Conversation::new(&system, task, self.client.request_bound());
        if native {
            conversation = conversation.offering(tools());
        }
        let mut tally = Tally::default();
        let mut usage = Vec::new();
        let mut refused = 0_usize;
        let stop = loop {
            if tally.step().saturating_add(tally.declined) >= MAX_STEPS {
                break Stop::MaxTurnRequests;
            }
            let completion = match self.ask(&mut conversation) {
                Ok(completion) => completion,
                Err(stop) => break stop,
            };
            usage.push(completion.usage());
            if self.observer.cancelled() {
                break Stop::Cancelled;
            }
            // A reply past the bound is refused below; only its length enters the
            // conversation, so it cannot grow the next request.
            let (kept, parsed) = heard(&completion);
            // A reply that takes no step counts toward the bound: one that cannot be
            // read, or a batch of refused calls and the `done`s they hold back, when
            // a refused call comes first (larry#824).
            let unread = match parsed {
                Err(ref fault) => Some(fault),
                Ok(Heard::Batch(ref members))
                    if members
                        .iter()
                        .all(|member| matches!(member.step, Err(_) | Ok(Reply::Done(_)))) =>
                {
                    members
                        .first()
                        .and_then(|member| member.step.as_ref().err())
                }
                Ok(_) => None,
            };
            match unread {
                Some(fault) => {
                    refused = refused.saturating_add(1);
                    if refused >= MAX_REFUSED {
                        break self.refuse(format!(
                            "model: {MAX_REFUSED} replies in a row refused: {fault}"
                        ));
                    }
                }
                None => refused = 0,
            }
            match parsed {
                Ok(Heard::Step(step)) => {
                    let (answer, stop) = self.take_step(&mut tally, step)?;
                    if let Some(answer) = answer {
                        conversation.push(kept, answer);
                    }
                    if let Some(stop) = stop {
                        break stop;
                    }
                }
                Ok(Heard::Batch(members)) => {
                    let (answers, stop) = self.take_batch(&mut tally, members)?;
                    // A batch that stopped the session is sent back to no one.
                    match stop {
                        Some(stop) => break stop,
                        None => conversation.push_batch(kept, answers),
                    }
                }
                Err(fault) => {
                    let fault = fault.to_string();
                    conversation.push(kept, Answer::Refused { fault });
                }
            }
        };
        Ok(Steps {
            stop,
            tally,
            usage,
            compaction: conversation.json(),
            protocol: if conversation.offers_tools() {
                "tools"
            } else {
                "json"
            },
        })
    }

    /// Takes the calls of one reply in order, each through [`Turn::take_step`],
    /// and answers each one. A refused call runs nothing; a `done` behind a
    /// declined or refused call is not taken; a `done`, a cancel, a halt or the
    /// step bound ends the batch there, and the calls behind it never run.
    fn take_batch(
        &mut self,
        tally: &mut Tally,
        members: Vec<Member>,
    ) -> Result<(Vec<Answer>, Option<Stop>), ExecError> {
        let mut answers = Vec::with_capacity(members.len());
        let mut held = false;
        for member in members {
            if self.observer.cancelled() {
                return Ok((answers, Some(Stop::Cancelled)));
            }
            if tally.step().saturating_add(tally.declined) >= MAX_STEPS {
                return Ok((answers, Some(Stop::MaxTurnRequests)));
            }
            let step = tally.step();
            let answer = match member.step {
                Err(fault) => {
                    held = true;
                    unrun(step, &member.call.name, format!("refused: {fault}"))
                }
                Ok(Reply::Done(_)) if held => {
                    unrun(step, &member.call.name, String::from(HELD_DONE))
                }
                Ok(reply) => {
                    let declined = tally.declined;
                    match self.take_step(tally, reply)? {
                        (Some(answer), None) => {
                            held = held || tally.declined > declined;
                            answer
                        }
                        (_, stop) => return Ok((answers, stop)),
                    }
                }
            };
            answers.push(answer);
        }
        Ok((answers, None))
    }

    /// Takes one parsed reply: done ends the session; everything else is put to
    /// the person and runs only on a yes.
    fn take_step(&mut self, tally: &mut Tally, reply: Reply) -> Result<Outcome, ExecError> {
        let step = tally.step();
        match reply {
            Reply::Done(summary) => {
                self.observer.message(&summary);
                Ok((None, Some(Stop::EndTurn)))
            }
            Reply::Command(command) => {
                if let Some(withheld) = self.consent(tally, step, &command, DECLINED) {
                    return Ok(withheld);
                }
                let (answer, result) = self.run_step(step, command)?;
                let interrupted = result.interrupted();
                tally.results.push(result.into_json());
                if interrupted {
                    tally.interrupted = tally.interrupted.saturating_add(1);
                }
                Ok((Some(answer), interrupted.then_some(Stop::Cancelled)))
            }
            Reply::Read { path } => {
                let summary = format!("read {path}");
                if let Some(withheld) = self.consent(tally, step, &summary, DECLINED_READ) {
                    return Ok(withheld);
                }
                Ok((Some(self.run_read(tally, step, summary, &path)), None))
            }
            Reply::Edit(edit) => {
                if let Some(withheld) = self.consent(tally, step, &proposal(&edit), DECLINED_EDIT) {
                    return Ok(withheld);
                }
                Ok((Some(self.run_edit(tally, step, &edit)), None))
            }
            Reply::Patch(patch) => {
                let summary = patch_proposal(&patch);
                if let Some(withheld) = self.consent(tally, step, &summary, DECLINED_PATCH) {
                    return Ok(withheld);
                }
                Ok((Some(self.run_patch(tally, step, &patch)), None))
            }
        }
    }

    /// Puts `summary` to the person as step `step`. `None` means run it;
    /// otherwise the outcome of not running it: a decline the model is told of
    /// with `status`, a refusal when nobody could answer, or a cancellation that
    /// arrived while the person decided.
    fn consent(
        &mut self,
        tally: &mut Tally,
        step: usize,
        summary: &str,
        status: &str,
    ) -> Option<Outcome> {
        match self.observer.approve(step, summary) {
            Approval::Run => self
                .observer
                .cancelled()
                .then_some((None, Some(Stop::Cancelled))),
            Approval::Decline => {
                tally.declined = tally.declined.saturating_add(1);
                let answer = Answer::Observed {
                    step,
                    command: summary.to_owned(),
                    status: status.to_owned(),
                    output: Some(String::new()),
                };
                Some((Some(answer), None))
            }
            Approval::Halt(line) => Some((None, Some(self.refuse(line)))),
        }
    }

    /// Runs `command` as step `step` and observes it: live output streams while the
    /// command runs (larry#252), and the person's cancel ends its whole group (larry#242).
    fn run_step(
        &mut self,
        step: usize,
        command: String,
    ) -> Result<(Answer, CommandResult), ExecError> {
        self.observer.started(step, &command);
        let argv = [String::from("sh"), String::from("-c"), command.clone()];
        let stream = self.observer.stream_callback();
        let result = run_command(
            &argv,
            self.place,
            &self.settings.path,
            self.settings.timeout,
            self.ledger,
            self.task_id,
            RunHooks::new(
                &|| self.observer.cancelled(),
                stream.as_ref(),
                self.limits,
                self.tenant,
            ),
        );
        self.observer.stream_dropped();
        let result = result?;
        // The model's view is redacted from the whole capture and cut after, so
        // a cut never leaves part of a key; the report keeps the real bytes.
        let shown = result
            .clone()
            .rewritten(|stream| self.redactor.observed(stream))
            .clipped()?;
        let result = result.clipped()?;
        let answer = Answer::Observed {
            step,
            command,
            status: status(&shown),
            output: Some(streams(&shown)),
        };
        self.observer
            .finished(step, &answer.text(), result.passed());
        Ok((answer, result))
    }

    /// The directory reads and edits happen in: the folder itself, or its confined copy.
    fn tree(&self) -> &Path {
        match self.place {
            Place::Open(path) | Place::Server(path) => path,
            Place::Confined(confine) => confine.tree(),
        }
    }

    /// Reads one approved file and shows the model its digest and text, or the
    /// typed refusal. The report keeps the digest and length, never the file.
    fn run_read(&mut self, tally: &mut Tally, step: usize, command: String, path: &str) -> Answer {
        self.observer.started(step, &command);
        tally.reads = tally.reads.saturating_add(1);
        let outcome = read_file(self.tree(), path).map(|view| {
            let record = json!({
                "step": step,
                "kind": "read",
                "path": path,
                "digest": view.digest.as_str(),
                "bytes": view.text.len(),
            });
            (record, "read", render_view(&view, &self.redactor))
        });
        let refused = json!({"step": step, "kind": "read", "path": path});
        self.close(tally, step, command, outcome, refused)
    }

    /// Applies one approved edit to the session tree and shows the model the
    /// digest it left, or the typed refusal, which wrote nothing. The report
    /// keeps both digests, never the texts.
    fn run_edit(&mut self, tally: &mut Tally, step: usize, edit: &Edit) -> Answer {
        let path = edit.path.as_str();
        let command = format!("edit {path}");
        self.observer.started(step, &command);
        tally.edits = tally.edits.saturating_add(1);
        let outcome = apply_edit(self.tree(), edit).map(|receipt| {
            let record = json!({
                "step": step,
                "kind": "edit",
                "path": path,
                "before_digest": receipt.before_digest.as_str(),
                "after_digest": receipt.after_digest.as_str(),
            });
            let shown = format!(
                "digest {} -> {}",
                receipt.before_digest, receipt.after_digest
            );
            (record, "edited", shown)
        });
        let refused = json!({"step": step, "kind": "edit", "path": path});
        self.close(tally, step, command, outcome, refused)
    }

    /// Applies one approved patch to the session tree and shows the model each
    /// file's digests, or the typed refusal, which wrote nothing. The report
    /// keeps one record with a receipt per file, never the patch text.
    fn run_patch(&mut self, tally: &mut Tally, step: usize, patch: &Patch) -> Answer {
        let command = String::from("patch");
        self.observer.started(step, &command);
        tally.edits = tally.edits.saturating_add(1);
        let log = Undo {
            ledger: self.ledger,
            task_id: self.task_id,
        };
        let outcome = apply_patch(self.tree(), patch, &log).map(|receipts| {
            let files: Vec<Value> = receipts
                .iter()
                .map(|receipt| {
                    json!({
                        "path": receipt.path.as_str(),
                        "before_digest": receipt.before_digest.as_deref(),
                        "after_digest": receipt.after_digest.as_deref(),
                    })
                })
                .collect();
            let record = json!({"step": step, "kind": "patch", "files": files});
            let shown: Vec<String> = receipts.iter().map(receipt_line).collect();
            (record, "patched", shown.join("\n"))
        });
        let refused = json!({"step": step, "kind": "patch"});
        self.close(tally, step, command, outcome, refused)
    }

    /// Ends a read's, an edit's or a patch's step: its record is kept, `refused`
    /// with the reason when it was refused, and the observer hears the step end
    /// once.
    fn close(
        &mut self,
        tally: &mut Tally,
        step: usize,
        command: String,
        outcome: Result<(Value, &str, String), EditError>,
        mut refused: Value,
    ) -> Answer {
        let passed = outcome.is_ok();
        let (record, status, output) = match outcome {
            Ok(done) => done,
            Err(cause) => {
                let refusal = cause.to_string();
                if let Some(record) = refused.as_object_mut() {
                    record.insert(String::from("refusal"), json!(refusal.as_str()));
                }
                // A refusal can name a path of this host; the report keeps it.
                (refused, "refused", self.redactor.observed(&refusal))
            }
        };
        tally.changes.push(record);
        let answer = Answer::Observed {
            step,
            command,
            status: status.to_owned(),
            output: Some(output),
        };
        self.observer.finished(step, &answer.text(), passed);
        answer
    }

    /// One completion over `conversation`, compacted first when it needs it and
    /// again each time the gateway answers that the request is past the model's
    /// window; the stop, said to the person, when there is none.
    fn ask(&mut self, conversation: &mut Conversation) -> Result<Completion, Stop> {
        loop {
            if self.observer.cancelled() {
                return Err(Stop::Cancelled);
            }
            let request = conversation
                .prepare(self.client)
                .map_err(|overflow| self.refuse(format!("model: {overflow}")))?;
            // The person's cancel ends the call in flight, not only the next one (larry#522).
            let observer = &self.observer;
            let sent = self
                .client
                .send_unless(&request, Some(&|| observer.interrupts_call()));
            match sent {
                Ok(completion) => return Ok(completion),
                Err(ModelError::Cancelled) => return Err(Stop::Cancelled),
                Err(cause) if cause.is_context_overflow() => conversation
                    .shrink(request.bytes(), cause.window())
                    .map_err(|overflow| self.refuse(format!("model: {cause}; {overflow}")))?,
                // A gateway that takes no tools (a 400, 404 or 422 whose code or
                // reason says `tool`, as OpenRouter, vLLM and Ollama word it) is
                // asked again in the JSON protocol, once, before anything was
                // said in tools (ADR 0185).
                Err(ModelError::Client {
                    status: 400 | 404 | 422,
                    ref detail,
                }) if conversation.may_drop_tools()
                    && detail.to_ascii_lowercase().contains("tool") =>
                {
                    conversation.drop_tools(&self.system(false));
                }
                Err(cause) => return Err(self.refuse(format!("model: {cause}"))),
            }
        }
    }

    /// Says `line` to the person and returns it as the session's refusal.
    fn refuse(&mut self, line: String) -> Stop {
        self.observer.message(&line);
        Stop::Refusal(line)
    }
}

#[cfg(test)]
#[path = "sim_turn.rs"]
mod sim;

#[cfg(test)]
mod tests {
    use super::{MAX_PATCH_REPLY_BYTES, MAX_REPLY_BYTES, kept_reply};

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
}
