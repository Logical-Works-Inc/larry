//! A terminal session (larry#93): the model works in one directory, choosing one step per
//! reply until it says it is done; what a Terminal-Bench task asks of an agent, and what
//! `larry acp` runs for Harbor.
//!
//! The session passes the executor's admission gate: its setup, each model call, each approved
//! step and the apply of its change are each one displayed `WorkProposal` and effect on the
//! session's runtime (larry#771, ADR 0201). On the host (`larry acp`) it needs every executor
//! scope, `model.command` among them, which no default policy holds, so it runs only where an
//! operator granted it (a Harbor task container isolates the commands). Isolated (the terminal
//! frontend, larry#243) every command runs in a confined copy of the folder (`super::island`),
//! the folder changes only when the person approves the closing diff, and the default policy
//! suffices. The model is told its directory is `.`, and what it observes passes
//! `super::redact` first (larry#589).
//!
//! Each reply is one step: on a route with function tools one call of `shell`, `read`, `grep`,
//! `glob`, `edit`, `apply_patch` or `done` (ADR 0185), otherwise one JSON object: `{"command": "<sh -c text>"}`,
//! `{"read": "<path>"}` or `{"read": {"path", "offset", "limit"}}`, `{"grep": {"pattern", ...}}`, `{"glob": "<glob>"}`, `{"edit": {"path", "old", "new", "expect_digest"}}`,
//! `{"patch": {"text", "expect_digests"}}` or `{"done": "<summary>"}`; the report's
//! `session.protocol` names which. Each command runs in its own process group under the
//! executor's timeout, tracked in the ledger so the next start reaps it after a kill -9; the
//! model sees the exit status and each stream's first 2 KiB and last 6 KiB (larry#512). A read
//! shows the file's BLAKE3 digest and a numbered window of at most 2,000 lines and 16 KiB, and
//! `grep` and `glob` search the folder through held descriptors (larry#586, larry#948, ADR 0267); an edit applies only to a file
//! that still has that digest (larry#606). Auto-compaction (`super::compact`, larry#235) keeps
//! each request inside the model's window. The loop (`super::session_turn`) stops at `done`, at
//! 256 steps, at three refused replies in a row, at a model refusal, or at a cancellation
//! (checked before every model call and step, polled while a command runs, killing its process
//! group and counted interrupted, larry#242). The sealed report records every command in
//! `results`, every read and edit in `changes`, and what compaction did.

use std::cell::OnceCell;
use std::path::Path;

use lgwks_macros::Error;
use lgwks_std::json::{self, Value, json};

use super::ExecError;
use super::Ledger;
use super::Report;
use super::Settings;
use super::author::run_client;
use super::digest_hex;
use super::finish::Gate;
use super::gate::{self, Subject};
use super::identity::fresh_id;
use super::island::{Island, Isolation};
use super::redact::Redactor;
use super::run::{Place, StreamCallback};
use super::session_turn::{Bench, Steps, Turn};
use super::workspace::report_members;
use crate::model::Usage;

/// A terminal session's reply protocol: one JSON object per turn, parsed and
/// refused with an exact reason the model can retry from (larry#545).
#[path = "session_reply.rs"]
pub(crate) mod reply;
/// Largest instruction a session takes, in bytes.
pub(crate) const MAX_INSTRUCTION_BYTES: usize = 65_536;
/// Largest model reply the session parses or keeps in the conversation, in bytes.
pub(super) const MAX_REPLY_BYTES: usize = 8192;
/// Largest reply that says a patch, in bytes: its `apply_patch` arguments or its
/// whole `patch` object. A Messages request asks for at most 8,192 tokens, about
/// this much text (larry#716, ADR 0219).
pub(super) const MAX_PATCH_REPLY_BYTES: usize = 32_768;
/// Largest command or summary one reply may carry, in bytes.
const MAX_COMMAND_BYTES: usize = 4096;

/// Why a session was refused before anything ran.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SessionError {
    /// The instruction is empty or blank.
    #[error("the instruction is empty")]
    EmptyInstruction,
    /// The instruction is over 64 KiB.
    #[error("the instruction is {len} bytes, over {}", MAX_INSTRUCTION_BYTES)]
    InstructionTooLarge {
        /// Its length in bytes.
        len: usize,
    },
    /// The instruction holds a NUL byte.
    #[error("the instruction holds a NUL byte")]
    NulInInstruction,
    /// The working directory is not a directory Larry can work in.
    #[error("the working directory is not a directory")]
    NotADirectory,
}

/// Why a session ended; the names are the Agent Client Protocol's stop reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Stop {
    /// The model said it was done.
    EndTurn,
    /// The session took 256 steps.
    MaxTurnRequests,
    /// The gate, the model gateway or the replies refused; the reason says which.
    Refusal(String),
    /// The client cancelled the session.
    Cancelled,
}

impl Stop {
    /// The stop reason's wire name.
    pub(crate) const fn name(&self) -> &'static str {
        match *self {
            Self::EndTurn => "end_turn",
            Self::MaxTurnRequests => "max_turn_requests",
            Self::Refusal(_) => "refusal",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The person's answer to one command, before it runs (larry#239).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Approval {
    /// Run it.
    Run,
    /// Do not run it; the model is told and may choose another.
    Decline,
    /// Nobody could answer: run nothing and end the session as a refusal saying
    /// this (larry#507).
    Halt(String),
}

/// The person's answer to the change a session made in its copy of their folder (larry#243).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Handoff {
    /// Apply exactly the diff shown to the folder.
    Apply,
    /// Leave the folder as it is.
    Discard,
}

/// What a session reports while it runs, and how it learns it was cancelled.
pub(crate) trait Observer {
    /// The session ended with `summary` as the change its commands made in the copy of
    /// the person's folder; the folder changes only when this answers [`Handoff::Apply`].
    /// The answer for an observer nobody can ask is to discard.
    fn review(&mut self, _summary: &[String]) -> Handoff {
        Handoff::Discard
    }
    /// The change in full, as a unified diff of at most 1 MiB, offered once just before
    /// [`Observer::review`] so a frontend can show it while the person decides (larry#244).
    fn diff(&mut self, _text: &str) {}
    /// A nonblocking callback for live command output, when the frontend can paint it.
    fn stream_callback(&mut self) -> Option<StreamCallback> {
        None
    }
    /// Reports callback chunks dropped at the bounded event channel.
    fn stream_dropped(&mut self) {}
    /// What became of that change: `line` says so, and `applied` whether it is in the folder.
    /// An observer that records nothing leaves this alone.
    fn handed(&mut self, _line: &str, _applied: bool) {}
    /// The model asks to take step `step`, which `command` describes: a shell
    /// command, `read <path>` or an edit with its texts. Nothing happens unless this
    /// answers [`Approval::Run`]. A frontend asks the person; `larry acp` asks its
    /// client through `session/request_permission` (larry#507).
    /// No default: every observer says aloud whether a step may run (larry#239).
    fn approve(&mut self, step: usize, command: &str) -> Approval;
    /// Step `step` is about to run `command`. An observer that records nothing
    /// leaves this alone.
    fn started(&mut self, _step: usize, _command: &str) {}
    /// Step `step` ended; `observation` is what the model is shown, `passed` its
    /// exit 0, or that the read or change was not refused. Called once per step.
    /// An observer that records nothing leaves this alone.
    fn finished(&mut self, _step: usize, _observation: &str, _passed: bool) {}
    /// A message for the person: the model's summary or the reason the session stopped.
    /// An observer with nobody to tell leaves this alone.
    fn message(&mut self, _text: &str) {}
    /// A piece of the text the model is writing, as its streamed reply lands (larry#508).
    /// It is a draft: the step the reply takes is judged only once the reply is whole. An
    /// observer with nobody to show it leaves this alone.
    fn drafted(&mut self, _text: &str) {}
    /// Whether the client has cancelled the session. An observer nobody can stop
    /// leaves this alone, which never stops the session early.
    fn cancelled(&self) -> bool {
        false
    }
    /// Whether a cancel must end the model call in flight (larry#522). It is polled for as
    /// long as the call waits, so it answers from state alone and counts nothing.
    fn interrupts_call(&self) -> bool {
        self.cancelled()
    }
}

/// Checks a session's instruction and directory before anything runs.
pub(crate) fn check(instruction: &str, cwd: &Path) -> Result<(), SessionError> {
    if instruction.trim().is_empty() {
        return Err(SessionError::EmptyInstruction);
    }
    if instruction.len() > MAX_INSTRUCTION_BYTES {
        return Err(SessionError::InstructionTooLarge {
            len: instruction.len(),
        });
    }
    if instruction.contains('\0') {
        return Err(SessionError::NulInInstruction);
    }
    let Ok(meta) = std::fs::metadata(cwd) else {
        return Err(SessionError::NotADirectory);
    };
    if meta.is_dir() {
        Ok(())
    } else {
        Err(SessionError::NotADirectory)
    }
}

/// How a session ended, with its sealed report.
#[derive(Debug)]
pub(crate) struct Ended {
    /// Why it ended.
    pub(crate) stop: Stop,
    /// The report sealed under the state directory's key.
    pub(crate) report: Report,
}

/// The `authored` usage array of a sealed session report: one entry per model
/// completion, so `larry eval` prices a session task like a brief (larry#217).
fn authored_usage(usage: &[Option<Usage>]) -> Vec<Value> {
    usage
        .iter()
        .map(|spent| {
            json!({
                "prompt_tokens": spent.map(|value| value.prompt_tokens),
                "completion_tokens": spent.map(|value| value.completion_tokens),
                "cached_tokens": spent.and_then(|value| value.cached_tokens),
                "cache_write_tokens": spent.and_then(|value| value.cache_write_tokens),
            })
        })
        .collect()
}

/// The one denial line of a report the gate sealed without running anything.
pub(super) fn denial(report: &Report) -> String {
    let first = report
        .json()
        .get("denied")
        .and_then(lgwks_std::json::Value::as_array)
        .and_then(|lines| lines.first())
        .and_then(lgwks_std::json::Value::as_str);
    match first {
        Some(line) => line.to_owned(),
        None => String::from("gate: the session was denied"),
    }
}

/// Which authorization a terminal session runs under: the tenant door or the
/// narrower evaluator route beneath `<state>/eval` (larry#207).
#[derive(Debug, Clone, Copy)]
pub(crate) enum SessionDoor {
    /// A person's door: the tenant allowlist, open until its first root row.
    Tenant,
    /// An evaluator-owned origin: only beneath `<state>/eval`.
    Eval,
}

/// Runs a terminal session on `instruction` in `cwd`, reporting through `observer`.
/// A refusal by the gate seals a report that ran nothing; a fault outside the
/// session's doing (the ledger, a process group) is a typed error.
pub(crate) fn run_session(
    instruction: &str,
    cwd: &Path,
    settings: &Settings,
    isolation: Isolation,
    observer: &mut dyn Observer,
    door: SessionDoor,
) -> Result<Ended, ExecError> {
    check(instruction, cwd).map_err(ExecError::Session)?;
    // A host that cannot confine refuses here, before the ledger, the model or a copy.
    isolation.check()?;
    let prepared = super::prepared::prepare(settings)?;
    let repository = match door {
        SessionDoor::Tenant => prepared.ledger.authorized_repo(
            prepared.tenant_text.as_str(),
            settings.state_dir(),
            cwd,
            settings.is_local(),
        )?,
        SessionDoor::Eval => Ledger::authorized_eval_repo(settings.state_dir(), cwd)?,
    };
    // An evaluator's session reads the origin's skills, never a person's.
    let home = match door {
        SessionDoor::Tenant => settings.skills_home(),
        SessionDoor::Eval => None,
    };
    run_session_prepared(
        instruction,
        (&repository, home),
        settings,
        isolation,
        observer,
        &prepared,
    )
}

/// The confined copy an isolated session works in; `None` on the host.
fn open_island(
    isolation: Isolation,
    settings: &Settings,
    task_id: &str,
    cwd: &Path,
) -> Result<Option<Island>, ExecError> {
    match isolation {
        Isolation::Host => Ok(None),
        Isolation::Workspace(platform) => Island::open(platform, settings, task_id, cwd).map(Some),
    }
}

/// What a session keeps from its model: the settings' keys and host directories,
/// the folder it works in and, in a copy, the copy's tree and scratch (larry#589).
fn session_redactor(
    settings: &Settings,
    ledger: &Ledger,
    cwd: &Path,
    island: Option<&Island>,
) -> Result<Redactor, ExecError> {
    let mut redactor = settings.redactor(ledger)?;
    redactor.hide(cwd, ".");
    if let Some(Place::Confined(confine)) = island.map(Island::place) {
        redactor.hide(confine.tree(), ".");
        redactor.hide(confine.scratch(), "$TMPDIR");
    }
    Ok(redactor)
}

/// The report body of a finished turn: what ran, what it changed, what stopped it
/// and, for a session in a copy, that change whole or cut (larry#206). The stop
/// comes back beside it.
fn turn_body(
    (task_id, task_digest): (&str, &str),
    done: Steps,
    route: &Value,
    isolation: Isolation,
    isle: Option<&Island>,
) -> (Value, Stop) {
    let authored = authored_usage(&done.usage);
    let commands = done.tally.results.len();
    let mut body = json!({
        "task_id": task_id,
        "task_digest": task_digest,
        "diff": null,
        "results": done.tally.results,
        "changes": done.tally.changes,
        "authored": authored,
        "denied": done.denied.into_iter().collect::<Vec<String>>(),
        "session": {
            "stop": done.stop.name(),
            "commands": commands,
            "reads": done.tally.reads,
            "edits": done.tally.edits,
            "declined": done.tally.declined,
            "interrupted": done.tally.interrupted,
            "route": route,
            "protocol": done.protocol,
            "verification": Gate::report(done.tally.verified.as_ref().map(|&(ref check, step)| (check.as_str(), step))),
            "compaction": done.compaction,
            "isolation": match isle {
                Some(isle) => isle.describe(),
                None => json!({ "mode": isolation.name() }),
            },
            "handoff": done.handoff.name(),
        },
    });
    if isle.is_some()
        && let Some(object) = body.as_object_mut()
    {
        for (name, member) in report_members(done.diff) {
            object.insert(name.to_owned(), member);
        }
    }
    (body, done.stop)
}

/// Runs the session in an already authorized directory: the route, the model,
/// the gated effects and the sealed report. The setup effect reads the skills
/// from that directory and, with one, from the person's home (larry#795).
fn run_session_prepared(
    instruction: &str,
    (cwd, home): (&Path, Option<&Path>),
    settings: &Settings,
    isolation: Isolation,
    observer: &mut dyn Observer,
    prepared: &super::prepared::Prepared,
) -> Result<Ended, ExecError> {
    let ledger = &prepared.ledger;
    let route = settings.route(ledger, None)?;
    let config = settings.model_config(&route)?;
    let document = json::to_vec(&json!({"session": {"cwd": cwd.to_string_lossy(), "instruction": instruction, "isolation": isolation.name()}})).map_err(|cause| ExecError::Gate(cause.into()))?;
    let task_id = fresh_id()?;
    let task_digest = digest_hex(&document);
    // The retry budget's timeline, built before anything is copied, so a host whose clock
    // refuses copies nothing (larry#436).
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    let client = run_client(settings, &route, config, clock, &task_id);
    let island: OnceCell<Option<Island>> = OnceCell::new();
    let mut stop = None;
    let subject = Subject {
        required: isolation.required(),
        path: cwd,
        bytes: &document,
    };
    let admission = gate::Gate {
        settings,
        task_id: &task_id,
        task_digest: &task_digest,
        tenant: prepared.tenant,
        seal: prepared.seal(),
        clock: crate::runtime::live_clock().map_err(ExecError::Gate)?,
        // A session is stopped by its own person, so none outside it withdraws it.
        withdrawal: None,
        // It names no idempotency key, so no retry answers from a kept report.
        record: None,
    };
    // The session's first effect: opened inside the gate, so a denied session copies nothing
    // and reads no skill.
    let (opened, run_id) = (&island, task_id.as_str());
    let setup = move || {
        let copy = open_island(isolation, settings, run_id, cwd)?;
        let redactor =
            session_redactor(settings, ledger, cwd, opened.get_or_init(|| copy).as_ref())?;
        let skills = super::skills::load(ledger, &prepared.tenant_text, cwd, home)?;
        Ok((redactor, skills))
    };
    let eyes: &mut dyn Observer = &mut *observer;
    // Each model call, step and apply is then its own effect (larry#771).
    let report = gate::admit_session(subject, admission, setup, |(redactor, skills), commands| {
        let isle = island.get().and_then(Option::as_ref);
        let turn = Turn {
            bench: Bench {
                client: &client,
                settings,
                ledger,
                limits: prepared.limits,
                task_id: &task_id,
                tenant: &prepared.tenant_text,
                place: match isle {
                    Some(isle) => isle.place(),
                    None => Place::Open(cwd),
                },
            },
            session: &task_digest,
            island: isle,
            origin: cwd,
            redactor,
            // The route's words lead the system turn (larry#205).
            template: route.prompt(),
            skills: skills.section,
            observer: eyes,
        };
        let done = turn.run(instruction, commands)?;
        let named = (task_id.as_str(), task_digest.as_str());
        let (mut body, ended) = turn_body(named, done, &route.seal(), isolation, isle);
        super::skills::name_sent(&mut body, skills.record);
        stop = Some(ended);
        Ok(Report::sealed(body, &prepared.seal_key, prepared.seal_id))
    })?;
    let stop = match stop {
        Some(stop) => stop,
        None => {
            let line = denial(&report);
            observer.message(&line);
            Stop::Refusal(line)
        }
    };
    Ok(Ended { stop, report })
}

#[cfg(test)]
mod issue207_tests {
    use super::{Approval, Isolation, Observer, run_session};
    use crate::executor::gate;
    use crate::executor::sim_tree::scratch;
    use crate::executor::{Ledger, Settings};

    /// An observer that must never be reached by a refusal before model setup.
    struct QuietObserver;

    impl Observer for QuietObserver {
        fn approve(&mut self, _step: usize, _command: &str) -> Approval {
            Approval::Decline
        }
    }

    /// A remote ACP session must refuse an unallowlisted cwd before route or model resolution.
    #[test]
    fn sim_session_refuses_an_unallowlisted_cwd_before_model()
    -> Result<(), Box<dyn std::error::Error>> {
        let state = scratch("issue207-session-state")?;
        let work = scratch("issue207-session-work")?;
        let policy = gate::session_scopes();
        let state_text = state.to_string_lossy().into_owned();
        let path = std::env::var("PATH")?;
        let key = crate::executor::sim_tree::key_file(&state)?
            .display()
            .to_string();
        let settings = Settings::remote_from_env({
            move |name| match name {
                "LARRY_STATE_DIR" => Some(state_text.clone()),
                "PATH" => Some(path.clone()),
                "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
                _ => None,
            }
        })?;
        Ledger::open(&state)?.set_tenant_policy(settings.tenant_text(), &policy)?;
        let mut observer = QuietObserver;
        assert!(matches!(
            run_session(
                "read this repository",
                &work,
                &settings,
                Isolation::Host,
                &mut observer,
                super::super::SessionDoor::Tenant,
            ),
            Err(super::super::ExecError::RepoNotAllowed { .. })
        ));
        Ok(())
    }
}

#[cfg(test)]
#[path = "sim_session.rs"]
pub(super) mod sim;

#[cfg(test)]
#[path = "sim_run_session.rs"]
mod sim_run;
