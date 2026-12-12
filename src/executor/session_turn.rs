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
//!
//! Each model call, each approved step and the apply of the change is its own effect
//! on the session's runtime (larry#771, ADR 0201): its work (`hands`) runs only inside
//! the gate's reach for it, so a withdrawal between two of them stops the second.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;

use crate::contracts::authority::Scope;
use lgwks_std::json::{self, Value, json};

use self::hands::{Closed, Hands};
use super::ExecError;
use super::Ledger;
use super::Settings;
use super::author::is_writable_path;
use super::compact::{Answer, Conversation};
use super::digest_hex;
use super::edit::Edit;
use super::finish::{Finish, Gate, Verdict};
use super::gate::steps::{Commands, Reach, Spec};
use super::island::{Island, Outcome as Offered};
use super::ledger::checkpoints::{
    Checkpoint, CheckpointError, MAX_CHECKPOINT_BYTES, MAX_CHECKPOINTS,
};
use super::outputs::Outputs;
use super::patch::Patch;
use super::redact::Redactor;
use super::rlimit::CommandLimits;
use super::run::{CommandResult, Place};
use super::search::{glob_proposal, grep_proposal, read_proposal};
use super::session::reply::{Heard, Member, Reply, heard, tools};
use super::session::{Approval, Observer, Stop};
use super::workspace::Diff;
use crate::faults::Fault;
use crate::governance::read::open_regular;
use crate::model::{Completion, ModelClient, ModelError, Usage};

/// What each effect of a session does (larry#771).
#[path = "session_hands.rs"]
mod hands;

/// Most steps one session takes before it stops with `MaxTurnRequests`. The
/// conversation is bounded by compaction, not by this; it bounds the report, whose
/// records are at most 256 times 21 KiB (a record holds no file, edit or patch
/// text, and a patch names at most 16 files).
const MAX_STEPS: usize = 256;

/// Most replies in a row the session refuses before it stops.
const MAX_REFUSED: usize = 3;

/// The standing instruction of every session.
pub(super) const SYSTEM: &str = "You are Larry, a terminal agent. You work in the directory named below. Reply with exactly one JSON object and nothing else: {\"command\": \"<one shell command>\"} runs it with sh -c in that directory and shows you its exit status and output; {\"read\": \"<repo-relative path>\"} shows you that file's numbered lines and the whole file's digest, and {\"read\": {\"path\": \"<path>\", \"offset\": <first line, negative from the end>, \"limit\": <lines, at most 2000>}} shows a window of it; {\"grep\": {\"pattern\": \"<regex>\", \"path\": \"<optional directory or file>\", \"include\": \"<optional glob>\", \"ignore_case\": <optional true>}} shows the matching lines of the folder's files by path and line; {\"glob\": \"<glob>\"} lists the files it matches; {\"edit\": {\"path\": \"<repo-relative path>\", \"old\": \"<text in the file>\", \"new\": \"<its replacement>\", \"expect_digest\": \"<the digest your last read or edit of the file showed>\"}} replaces the one place old matches, and is refused when the digest is stale or the match is missing or ambiguous; {\"patch\": {\"text\": \"<a patch from *** Begin Patch to *** End Patch with *** Add File: , *** Update File: (optional *** Move to: ) with @@ hunks, and *** Delete File: sections>\", \"expect_digests\": {\"<path you update or delete>\": \"<its digest>\"}}} changes up to 16 files, all or none; {\"read_output\": {\"ref\": \"<the ref a cut output's status named>\", \"offset\": <first byte>, \"length\": <bytes, at most 8192>}} shows that range of the whole output without running the command again; {\"finish\": {\"summary\": \"<one-line summary>\", \"check\": \"<the exact command you ran last that proves the work>\", \"artifacts\": [\"<optional path the task asks for>\"]}} ends the task once that check passed as your last command after your last change: the first finish shows a checklist and the same finish again ends; {\"done\": \"<one-line summary>\"} ends the task unverified. Read a file before you edit it. Search with grep and glob, not shell. Every command, read, search, edit and patch runs only after the person approves. Send one object per reply.";

/// The standing instruction of a session that offers its steps as tools.
pub(super) const SYSTEM_TOOLS: &str = "You are Larry, a terminal agent. You work in the directory named below. Call a tool in every reply: shell runs a command, read shows numbered lines of a file and its digest, grep and glob search the folder, read_output shows a range of a cut output by its ref, edit and apply_patch change files, finish ends the task on proof: its check must be your last command, pass, and follow your last change; call it once for a checklist and again to end. done ends the task unverified. One reply may call up to 16 tools; they run in order. Read a file before you edit it. Search with grep and glob, not shell. Every command, read, search, edit and patch runs only after the person approves.";

/// What a `done` that follows a declined or refused call of its reply is
/// answered, so the model reads that result before it ends the task.
const HELD_DONE: &str =
    "not run: an earlier call of this reply was declined or refused; read its result first";

/// What the model is shown for a command the person declined.
const DECLINED: &str = "not run: the person declined this command";

/// What the model is shown for a read the person declined.
const DECLINED_READ: &str = "not run: the person declined this read";

/// What the model is told when the person declines a search.
const DECLINED_SEARCH: &str = "not run: the person declined this search";

/// What the model is shown for an edit the person declined.
const DECLINED_EDIT: &str = "not run: the person declined this edit";

/// What the model is shown for a patch the person declined.
const DECLINED_PATCH: &str = "not run: the person declined this patch";

/// Where a session's effects are admitted, one at a time (larry#771): the work of each runs
/// only inside the gate's reach for it.
pub(super) trait Fence<'env> {
    /// Runs `work` as the effect `spec`, or says what refused it.
    fn reach<R: 'env>(
        &mut self,
        spec: Spec,
        work: impl FnOnce() -> Result<R, ExecError> + 'env,
    ) -> Result<Reach<R>, ExecError>;
}

impl<'env> Fence<'env> for Commands<'env, '_> {
    fn reach<R: 'env>(
        &mut self,
        spec: Spec,
        work: impl FnOnce() -> Result<R, ExecError> + 'env,
    ) -> Result<Reach<R>, ExecError> {
        self.effect(spec, work)
    }
}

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
    /// What the verification gate has seen (larry#559).
    pub(super) gate: Gate,
    /// The check and its step when the session ended by an accepted finish.
    pub(super) verified: Option<(String, usize)>,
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
    /// The line of the effect the gate refused, which ended the session (larry#771).
    pub(super) denied: Option<String>,
    /// What became of the change made in the copy of the person's folder.
    pub(super) handoff: Offered,
    /// That change, when the session ended by its own `done` in a copy.
    pub(super) diff: Option<Diff>,
}

/// What one reply came to: what the model is shown for it, if anything, and the
/// stop that ends the session, if it ended.
type Outcome = (Option<Answer>, Option<Stop>);

/// What every effect of one session works with, shared by its door and its loop.
#[derive(Clone, Copy)]
pub(super) struct Bench<'a> {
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
}

/// One session's loop: what it works with, built by its door.
pub(super) struct Turn<'a> {
    /// What every effect works with.
    pub(super) bench: Bench<'a>,
    /// The session document's digest, which every effect's bytes bind to (larry#771).
    pub(super) session: &'a str,
    /// The copy the session works in, whose change is offered when it is done.
    pub(super) island: Option<&'a Island>,
    /// The person's folder, which only an applied change from a copy writes.
    pub(super) origin: &'a Path,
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

/// The loop's own state: what it asks the fence for and what it has done.
struct Loop<'a, 'fence, F> {
    /// What every effect's work holds.
    hands: Hands<'a>,
    /// The session document's digest.
    session: &'a str,
    /// The route's prompt template.
    template: Option<&'a str>,
    /// Where each effect is admitted.
    fence: &'fence mut F,
    /// The records and counts of the steps.
    tally: Tally,
    /// How many model calls have been asked for, each its own effect.
    calls: usize,
    /// The line of the effect the gate refused.
    denied: Option<String>,
    /// The copy the session works in, whose base and tree each checkpoint names.
    island: Option<&'a Island>,
}

/// How a command ended when it did not exit 0, as the gate names it; `None` when it did.
fn failure(result: &CommandResult) -> Option<String> {
    let exceeded = result.exceeded();
    if !result.interrupted() && !result.timed_out() && !exceeded.is_empty() {
        return Some(format!("passed its {} limit", exceeded.join(" and ")));
    }
    match (result.timed_out(), result.interrupted(), result.exit_code()) {
        (_, true, _) => Some(String::from("was interrupted")),
        (true, false, _) => Some(String::from("timed out")),
        (false, false, Some(0)) => None,
        (false, false, Some(code)) => Some(format!("exited {code}")),
        (false, false, None) => Some(String::from("ended by a signal")),
    }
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

/// The system turn: the route's template when it names one, then the standing
/// instruction of the protocol.
fn system(template: Option<&str>, offered: bool) -> String {
    let standing = if offered { SYSTEM_TOOLS } else { SYSTEM };
    match template {
        Some(template) => format!("{template}\n{standing}"),
        None => String::from(standing),
    }
}

impl<'a> Turn<'a> {
    /// Asks, runs and observes until a stop, each model call, step and apply as its own
    /// effect on `fence`, and returns the stop with each step's record, what compaction
    /// did, what each completion cost and what became of the change.
    pub(super) fn run<F: Fence<'a>>(
        self,
        instruction: &str,
        fence: &mut F,
    ) -> Result<Steps, ExecError> {
        let Turn {
            bench,
            session,
            island,
            origin,
            redactor,
            template,
            skills,
            observer,
        } = self;
        // The model works in `.`, wherever that is on this host, and the person's
        // words reach it with their keys masked (larry#589).
        let asked = redactor.masked(instruction);
        let skills = redactor.observed(&skills);
        let task = format!("Working directory: .\n\n{skills}Task:\n{asked}");
        // Every kind's adapter speaks tools (ADR 0185, ADR 0196, ADR 0238); only a
        // gateway that refuses them turns the session to the JSON protocol.
        let mut conversation =
            Conversation::new(&system(template, true), task, bench.client.request_bound())
                .offering(tools());
        let mut turn = Loop {
            hands: Hands {
                bench,
                redactor: Rc::new(redactor),
                observer: Rc::new(RefCell::new(observer)),
                outputs: Rc::new(RefCell::new(Outputs::default())),
            },
            session,
            template,
            fence,
            tally: Tally::default(),
            calls: 0,
            denied: None,
            island,
        };
        let mut usage = Vec::new();
        let mut stop = turn.converse(&mut conversation, &mut usage)?;
        let mut handoff = Offered::None;
        let mut diff = None;
        if let Some(isle) = island
            && stop == Stop::EndTurn
        {
            (handoff, diff) = turn.offer(isle, origin, &mut stop)?;
        }
        Ok(Steps {
            stop,
            tally: turn.tally,
            usage,
            compaction: conversation.json(),
            protocol: if conversation.offers_tools() {
                "tools"
            } else {
                "json"
            },
            denied: turn.denied,
            handoff,
            diff,
        })
    }
}

impl<'a, F: Fence<'a>> Loop<'a, '_, F> {
    /// One reply after another until a stop.
    fn converse(
        &mut self,
        conversation: &mut Conversation,
        usage: &mut Vec<Option<Usage>>,
    ) -> Result<Stop, ExecError> {
        let mut refused = 0_usize;
        loop {
            self.checkpoint(conversation, refused);
            if self.tally.step().saturating_add(self.tally.declined) >= MAX_STEPS {
                return Ok(Stop::MaxTurnRequests);
            }
            let completion = match self.ask(conversation)? {
                Ok(completion) => completion,
                Err(stop) => return Ok(stop),
            };
            usage.push(completion.usage());
            self.tally.gate.replied();
            if self.hands.cancelled() {
                return Ok(Stop::Cancelled);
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
                    if members.iter().all(|member| {
                        matches!(member.step, Err(_) | Ok(Reply::Done(_) | Reply::Finish(_)))
                    }) =>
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
                        return Ok(self.refuse(format!(
                            "model: {MAX_REFUSED} replies in a row refused: {fault}"
                        )));
                    }
                }
                None => refused = 0,
            }
            match parsed {
                Ok(Heard::Step(step)) => {
                    let (answer, stop) = self.take_step(step)?;
                    if let Some(answer) = answer {
                        conversation.push(kept, answer);
                    }
                    if let Some(stop) = stop {
                        return Ok(stop);
                    }
                }
                Ok(Heard::Batch(members)) => {
                    let (answers, stop) = self.take_batch(members)?;
                    // A batch that stopped the session is sent back to no one.
                    match stop {
                        Some(stop) => return Ok(stop),
                        None => conversation.push_batch(kept, answers),
                    }
                }
                Err(fault) => {
                    let fault = fault.to_string();
                    conversation.push(kept, Answer::Refused { fault });
                }
            }
        }
    }

    /// Writes the session's checkpoint before its next step (larry#886): the steps that ran,
    /// the copy's base and tree, and the state a resume needs, with `refused` replies in a row
    /// still open. A refused write is a secondary fault and the session goes on: the
    /// checkpoint before it stays the one a resume finds.
    fn checkpoint(&self, conversation: &Conversation, refused: usize) {
        let bench = self.hands.bench;
        let tally = &self.tally;
        let tree = self
            .island
            .map(Island::tree_id)
            .transpose()
            .map_err(CheckpointError::Tree);
        let written = tree.and_then(|tree| {
            let row = Checkpoint {
                tenant: bench.tenant,
                task_id: bench.task_id,
                step: tally.step(),
                base: self.island.map(Island::base),
                tree: tree.flatten(),
                state: json!({
                    "step": tally.step(),
                    "declined": tally.declined,
                    "reads": tally.reads,
                    "edits": tally.edits,
                    "interrupted": tally.interrupted,
                    "refused": refused,
                    "calls": self.calls,
                    "results": tally.results,
                    "changes": tally.changes,
                    "conversation": conversation.checkpoint(),
                }),
            };
            bench
                .ledger
                .checkpoint_save(&row, MAX_CHECKPOINTS, MAX_CHECKPOINT_BYTES)
        });
        // The fault channel carries text, as every secondary fault does: the typed cause is
        // spelt once, here, at the boundary.
        if let Err(cause) = written {
            let refused = format!("{cause}");
            bench
                .settings
                .faults()
                .emit(Fault::CheckpointUnwritten { refused });
        }
    }

    /// Takes the calls of one reply in order, each through [`Loop::take_step`]
    /// and so each its own effect, and answers each one. A refused call runs
    /// nothing; a `done` behind a declined or refused call is not taken; a
    /// `done`, a cancel, a halt, a refused effect or the step bound ends the
    /// batch there, and the calls behind it never run.
    fn take_batch(
        &mut self,
        members: Vec<Member>,
    ) -> Result<(Vec<Answer>, Option<Stop>), ExecError> {
        let mut answers = Vec::with_capacity(members.len());
        let mut held = false;
        for member in members {
            if self.hands.cancelled() {
                return Ok((answers, Some(Stop::Cancelled)));
            }
            if self.tally.step().saturating_add(self.tally.declined) >= MAX_STEPS {
                return Ok((answers, Some(Stop::MaxTurnRequests)));
            }
            let step = self.tally.step();
            let answer = match member.step {
                Err(fault) => {
                    held = true;
                    unrun(step, &member.call.name, format!("refused: {fault}"))
                }
                Ok(Reply::Done(_) | Reply::Finish(_)) if held => {
                    unrun(step, &member.call.name, String::from(HELD_DONE))
                }
                Ok(reply) => {
                    let declined = self.tally.declined;
                    match self.take_step(reply)? {
                        (Some(answer), None) => {
                            held = held || self.tally.declined > declined;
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
    /// the person and runs only on a yes, as its own effect.
    fn take_step(&mut self, reply: Reply) -> Result<Outcome, ExecError> {
        let step = self.tally.step();
        match reply {
            Reply::Done(summary) => {
                self.hands.observer.borrow_mut().message(&summary);
                Ok((None, Some(Stop::EndTurn)))
            }
            Reply::Finish(finish) => Ok(self.finish(step, &finish)),
            Reply::Command(command) => self.command(step, &command),
            Reply::Read { path, span } => {
                let summary = read_proposal(&path, span);
                if let Some(withheld) = self.consent(step, &summary, DECLINED_READ) {
                    return Ok(withheld);
                }
                let command = summary.clone();
                let scopes = BTreeSet::from([Scope::FileRead]);
                let ran = self.stepped(step, scopes, &summary, move |hands| {
                    Ok(hands.run_read(step, command, &path, span))
                })?;
                Ok(self.recorded(ran, |tally| &mut tally.reads))
            }
            // A search reads the tree and changes nothing: one `file.read` effect the
            // person approves, counted as a read (larry#948, ADR 0267).
            Reply::Grep(grep) => {
                let summary = grep_proposal(&grep);
                if let Some(withheld) = self.consent(step, &summary, DECLINED_SEARCH) {
                    return Ok(withheld);
                }
                let command = summary.clone();
                let scopes = BTreeSet::from([Scope::FileRead]);
                let ran = self.stepped(step, scopes, &summary, move |hands| {
                    Ok(hands.run_grep(step, command, &grep))
                })?;
                Ok(self.recorded(ran, |tally| &mut tally.reads))
            }
            Reply::Glob(glob) => {
                let summary = glob_proposal(&glob);
                if let Some(withheld) = self.consent(step, &summary, DECLINED_SEARCH) {
                    return Ok(withheld);
                }
                let command = summary.clone();
                let scopes = BTreeSet::from([Scope::FileRead]);
                let ran = self.stepped(step, scopes, &summary, move |hands| {
                    Ok(hands.run_glob(step, command, &glob))
                })?;
                Ok(self.recorded(ran, |tally| &mut tally.reads))
            }
            // Output this session already took and showed in part: no new effect, so no
            // question and no gate (larry#272, ADR 0240). It counts as a read and a step.
            Reply::ReadOutput {
                reference,
                offset,
                length,
            } => {
                let closed = self.hands.run_read_output(step, &reference, offset, length);
                Ok(self.recorded(Ok(closed), |tally| &mut tally.reads))
            }
            Reply::Edit(edit) => {
                let summary = proposal(&edit);
                if let Some(withheld) = self.consent(step, &summary, DECLINED_EDIT) {
                    return Ok(withheld);
                }
                let scopes = BTreeSet::from([Scope::FileWrite]);
                let path = edit.path.clone();
                let ran = self.stepped(step, scopes, &summary, move |hands| {
                    Ok(hands.run_edit(step, &edit))
                })?;
                let outcome = self.recorded(ran, |tally| &mut tally.edits);
                self.landed(step, Some(&path));
                Ok(outcome)
            }
            Reply::Patch(patch) => {
                let summary = patch_proposal(&patch);
                if let Some(withheld) = self.consent(step, &summary, DECLINED_PATCH) {
                    return Ok(withheld);
                }
                let scopes = BTreeSet::from([Scope::FileWrite]);
                let ran = self.stepped(step, scopes, &summary, move |hands| {
                    Ok(hands.run_patch(step, &patch))
                })?;
                let outcome = self.recorded(ran, |tally| &mut tally.edits);
                self.landed(step, None);
                Ok(outcome)
            }
        }
    }

    /// Puts a command to the person as step `step` and runs it on a yes, as its own effect;
    /// the gate hears how it ended (larry#559).
    fn command(&mut self, step: usize, command: &str) -> Result<Outcome, ExecError> {
        if let Some(withheld) = self.consent(step, command, DECLINED) {
            return Ok(withheld);
        }
        // A host command reaches whatever the host does; a confined one only its copy.
        let scopes = match self.hands.bench.place {
            Place::Open(_) | Place::Server(_) => BTreeSet::from([
                Scope::ProcessSpawn,
                Scope::ModelCommand,
                Scope::NetworkEgress,
            ]),
            Place::Confined(_) => BTreeSet::from([Scope::ProcessSpawn]),
        };
        let asked = command.to_owned();
        let ran = self.stepped(step, scopes, command, move |hands| {
            hands.run_step(step, asked)
        })?;
        let (answer, result) = match ran {
            Ok(ran) => ran,
            Err(stop) => return Ok((None, Some(stop))),
        };
        let interrupted = result.interrupted();
        self.tally.gate.command(step, command, failure(&result));
        self.tally.results.push(result.into_json());
        if interrupted {
            self.tally.interrupted = self.tally.interrupted.saturating_add(1);
        }
        Ok((Some(answer), interrupted.then_some(Stop::Cancelled)))
    }

    /// Tells the gate an edit or patch ran as `step`, whatever its outcome: a refusal can
    /// still leave a change (a patch whose rollback failed, an edit whose rename landed
    /// before a sync failed), so every one counts and the worst case is one more run of
    /// the check (larry#559). `path` names the file, else the patch's first file does.
    fn landed(&mut self, step: usize, path: Option<&str>) {
        let first = self
            .tally
            .changes
            .last()
            .and_then(|kept| kept.get("files"))
            .and_then(Value::as_array)
            .and_then(|files| files.first())
            .and_then(|file| file.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("a file");
        let path = path.unwrap_or(first).to_owned();
        self.tally.gate.changed(step, &path);
    }

    /// Judges a `finish` as step `step` (larry#559, ADR 0268): it reads the tree to find
    /// the artifacts and makes no effect, so it asks the person nothing. A refusal or the
    /// checklist is answered; the accepted repeat ends the session verified.
    fn finish(&mut self, step: usize, finish: &Finish) -> Outcome {
        let tree = self.hands.tree();
        let present = |path: &str| {
            is_writable_path(path) && open_regular(tree, Path::new(path), |_| Ok(())).is_ok()
        };
        let verdict = self.tally.gate.judge(finish, &present);
        let status = verdict.status();
        self.tally.changes.push(
            json!({"step": step, "kind": "finish", "check": finish.check,
                                       "artifacts": finish.artifacts, "verdict": status}),
        );
        let (text, passed) = match verdict {
            Verdict::Accepted { check, step: at } => {
                self.tally.verified = Some((check, at));
                self.hands.observer.borrow_mut().message(&finish.summary);
                return (None, Some(Stop::EndTurn));
            }
            Verdict::Checklist(text) => (text, true),
            Verdict::Refused(text) => (text, false),
        };
        let command = format!("finish {}", finish.check);
        self.hands.observer.borrow_mut().started(step, &command);
        let answer = self.hands.answered(step, command, status, text, passed);
        (Some(answer), None)
    }

    /// Keeps a read's, an edit's or a patch's record and counts it on `count`, or ends the
    /// session at the refusal of its effect.
    fn recorded(
        &mut self,
        ran: Result<Closed, Stop>,
        count: fn(&mut Tally) -> &mut usize,
    ) -> Outcome {
        match ran {
            Ok((record, answer)) => {
                let counted = count(&mut self.tally);
                *counted = counted.saturating_add(1);
                self.tally.changes.push(record);
                (Some(answer), None)
            }
            Err(stop) => (None, Some(stop)),
        }
    }

    /// The bytes one effect binds to: the session's digest and `named`.
    fn bound(&self, named: &Value) -> Result<Vec<u8>, ExecError> {
        json::to_vec(&json!({"session": self.session, "effect": named}))
            .map_err(|cause| ExecError::Gate(cause.into()))
    }

    /// Runs `work` as step `step`'s own effect, which needs `scopes` and is bound to what
    /// the person `approved`; the stop when the gate refuses it.
    fn stepped<R: 'a>(
        &mut self,
        step: usize,
        scopes: BTreeSet<Scope>,
        approved: &str,
        work: impl FnOnce(Hands<'a>) -> Result<R, ExecError> + 'a,
    ) -> Result<Result<R, Stop>, ExecError> {
        let bytes = self.bound(&json!({"step": step, "approved": approved}))?;
        let spec = Spec::step(self.hands.bench.task_id, step, scopes, bytes);
        let hands = self.hands.clone();
        Ok(match self.fence.reach(spec, move || work(hands))? {
            Reach::Ran(ran) => Ok(ran),
            Reach::Refused(line) => Err(self.withdrawn(line)),
        })
    }

    /// Puts `summary` to the person as step `step`. `None` means run it;
    /// otherwise the outcome of not running it: a decline the model is told of
    /// with `status`, a refusal when nobody could answer, or a cancellation that
    /// arrived while the person decided.
    fn consent(&mut self, step: usize, summary: &str, status: &str) -> Option<Outcome> {
        let approval = self.hands.observer.borrow_mut().approve(step, summary);
        match approval {
            Approval::Run => self
                .hands
                .cancelled()
                .then_some((None, Some(Stop::Cancelled))),
            Approval::Decline => {
                self.tally.declined = self.tally.declined.saturating_add(1);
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

    /// One completion over `conversation`, compacted first when it needs it and
    /// again each time the gateway answers that the request is past the model's
    /// window; the stop, said to the person, when there is none. Each send is its
    /// own effect, bound to the bytes it sends.
    fn ask(
        &mut self,
        conversation: &mut Conversation,
    ) -> Result<Result<Completion, Stop>, ExecError> {
        loop {
            if self.hands.cancelled() {
                return Ok(Err(Stop::Cancelled));
            }
            let request = match conversation.prepare(self.hands.bench.client) {
                Ok(request) => request,
                Err(overflow) => return Ok(Err(self.refuse(format!("model: {overflow}")))),
            };
            let size = request.bytes();
            let at = self.calls;
            self.calls = self.calls.saturating_add(1);
            let bytes = self.bound(&json!({"call": at, "request": digest_hex(request.body())}))?;
            let spec = Spec::asked(self.hands.bench.task_id, at, bytes);
            let hands = self.hands.clone();
            let cause = match self.fence.reach(spec, move || hands.send(&request)) {
                Ok(Reach::Ran(completion)) => return Ok(Ok(completion)),
                Ok(Reach::Refused(line)) => return Ok(Err(self.withdrawn(line))),
                Err(ExecError::Call(cause)) => cause,
                Err(other) => return Err(other),
            };
            match cause {
                ModelError::Cancelled => return Ok(Err(Stop::Cancelled)),
                cause if cause.is_context_overflow() => {
                    if let Err(overflow) = conversation.shrink(size, cause.window()) {
                        return Ok(Err(self.refuse(format!("model: {cause}; {overflow}"))));
                    }
                }
                // A gateway that takes no tools (a 400, 404 or 422 whose code or
                // reason says `tool`, as OpenRouter, vLLM and Ollama word it) is
                // asked again in the JSON protocol, once, before anything was
                // said in tools (ADR 0185).
                ModelError::Client {
                    status: 400 | 404 | 422,
                    ref detail,
                } if conversation.may_drop_tools()
                    && detail.to_ascii_lowercase().contains("tool") =>
                {
                    conversation.drop_tools(&system(self.template, false));
                }
                cause => return Ok(Err(self.refuse(format!("model: {cause}")))),
            }
        }
    }

    /// Offers the change the session made in its copy and, on the person's yes, applies it
    /// as its own effect; a refused apply writes nothing and ends the session as that
    /// refusal.
    fn offer(
        &mut self,
        island: &'a Island,
        origin: &'a Path,
        stop: &mut Stop,
    ) -> Result<(Offered, Option<Diff>), ExecError> {
        let diff = island.diff()?;
        let asked = island
            .proposed(diff.as_ref(), &mut **self.hands.observer.borrow_mut())
            .map(|yes| Diff {
                text: yes.text.clone(),
                truncated: yes.truncated,
                bytes: yes.bytes,
                digest: yes.digest.clone(),
            });
        let yes = match asked {
            Ok(yes) => yes,
            Err(settled) => return Ok((settled, diff)),
        };
        let bytes = self.bound(&json!({"apply": yes.digest.as_str()}))?;
        let spec = Spec::apply(self.hands.bench.task_id, self.tally.step(), bytes);
        let hands = self.hands.clone();
        let applying = self.fence.reach(spec, move || {
            Ok(island.apply(origin, &yes, &mut **hands.observer.borrow_mut()))
        })?;
        Ok(match applying {
            Reach::Ran(outcome) => (outcome, diff),
            Reach::Refused(line) => {
                self.hands.observer.borrow_mut().handed(
                    &format!("not applied: {line}; your folder is unchanged"),
                    false,
                );
                *stop = self.withdrawn(line);
                (Offered::Failed, diff)
            }
        })
    }

    /// Ends the session at an effect the gate refused, which the report names.
    fn withdrawn(&mut self, line: String) -> Stop {
        self.denied = Some(line.clone());
        self.refuse(line)
    }

    /// Says `line` to the person and returns it as the session's refusal.
    fn refuse(&mut self, line: String) -> Stop {
        self.hands.observer.borrow_mut().message(&line);
        Stop::Refusal(line)
    }
}

#[cfg(test)]
#[path = "sim_turn.rs"]
mod sim;
