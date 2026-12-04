//! Larry as a library (larry#882, ADR 0241): another product, moo first, runs a terminal
//! session in-process through one [`Host`]. The host answers each step's approval and the
//! hand-off, hears every event and may cancel; [`run`] runs the session in the confined
//! workspace copy of the folder, so a step runs only on the host's yes and the folder
//! changes only when [`Host::apply`] says so. `larry run` is this module's door from a shell.
//!
//! The crate's session observer stays private: the host sees a small, stable surface, and
//! the session's internals can change without breaking an embedder.
//!
//! # Example
//!
//! A host that lets the model read files and nothing else, and keeps the folder unchanged.
//! The package is `lgwks_larry`; name it `larry` in your manifest:
//! `larry = { package = "lgwks_larry", version = "0.0.5" }`.
//!
//! ```no_run
//! # use larry_demo as larry;
//! use larry::embed::{self, Event, Host};
//! use larry::executor::{ExecError, Settings, process_env};
//!
//! /// Says yes to reads only, and writes down how each step ended.
//! struct ReadOnly {
//!     ended: Vec<(usize, bool)>,
//! }
//!
//! impl Host for ReadOnly {
//!     fn approve(&mut self, _step: usize, command: &str) -> bool {
//!         command.starts_with("read ")
//!     }
//!     fn event(&mut self, event: Event<'_>) {
//!         if let Event::Finished { step, passed, .. } = event {
//!             self.ended.push((step, passed));
//!         }
//!     }
//! }
//!
//! fn main() -> Result<(), ExecError> {
//!     let settings = Settings::from_env(process_env()?)?;
//!     let folder = std::env::current_dir().map_err(ExecError::Input)?;
//!     let mut host = ReadOnly { ended: Vec::new() };
//!     let outcome = embed::run("Summarize README.md", &folder, &settings, &mut host)?;
//!     // `end_turn`, `max_turn_requests`, `refusal` or `cancelled`; the report is sealed.
//!     assert!(matches!(outcome.stop, "end_turn" | "max_turn_requests" | "refusal" | "cancelled"));
//!     Ok(())
//! }
//! ```
//!
//! The guide for embedders, with the `larry run` line protocol, is `docs/embedding.md`.

use std::path::Path;

use crate::executor::{
    Approval, ExecError, Handoff, Isolation, Observer, Report, SessionDoor, Settings, Stop,
    run_session,
};

/// Most bytes of the change's diff the adapter holds for the hand-off: the session offers at
/// most 1 MiB (larry#244).
const MAX_DIFF_BYTES: usize = 1 << 20;

/// One thing a session did, as the host hears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event<'a> {
    /// Step `step` is about to run `command`.
    Started {
        /// The step's number, from 0.
        step: usize,
        /// The command, read or change the step takes.
        command: &'a str,
    },
    /// Step `step` ended: `observation` is what the model is shown, `passed` its exit 0.
    Finished {
        /// The step's number.
        step: usize,
        /// What the model is shown.
        observation: &'a str,
        /// Exit 0, or a read or change that was not refused.
        passed: bool,
    },
    /// A piece of the reply the model is writing; never a step.
    Drafted(&'a str),
    /// The model's summary, or why the session stopped.
    Message(&'a str),
    /// What became of the change: `line` says so, `applied` whether it is in the folder.
    Handed {
        /// The line that says so.
        line: &'a str,
        /// Whether the change is in the folder.
        applied: bool,
    },
}

/// What embeds a session: the person or the product deciding for them.
pub trait Host {
    /// The model asks to take step `step`, which `command` describes. Nothing runs unless
    /// this answers `true`.
    fn approve(&mut self, step: usize, command: &str) -> bool;
    /// One thing the session did. A host that records nothing leaves this alone.
    fn event(&mut self, _event: Event<'_>) {}
    /// The session ended having changed `summary` in its copy; `diff` is the change in full.
    /// The folder changes only when this answers `true`.
    fn apply(&mut self, _diff: &str, _summary: &[String]) -> bool {
        false
    }
    /// Whether the person cancelled; polled while the model writes and before each step.
    fn cancelled(&self) -> bool {
        false
    }
}

/// How a session ended.
#[derive(Debug)]
#[non_exhaustive]
pub struct Outcome {
    /// The stop reason's Agent Client Protocol name: `end_turn`, `max_turn_requests`,
    /// `refusal` or `cancelled`.
    pub stop: &'static str,
    /// The reason, when the stop is a refusal.
    pub refusal: Option<String>,
    /// The report sealed under the state directory's key.
    pub report: Report,
}

/// Runs a terminal session on `instruction` in a confined copy of `cwd` under `settings`,
/// `host` answering every approval and the hand-off.
///
/// # Errors
///
/// The typed refusal when the instruction or folder is refused, the host cannot confine,
/// or the ledger or a process group fails; a gate refusal is an [`Outcome`] instead.
pub fn run(
    instruction: &str,
    cwd: &Path,
    settings: &Settings,
    host: &mut dyn Host,
) -> Result<Outcome, ExecError> {
    let mut adapter = Adapter::new(host);
    let ended = run_session(
        instruction,
        cwd,
        settings,
        Isolation::workspace(),
        &mut adapter,
        SessionDoor::Tenant,
    )?;
    let stop = ended.stop.name();
    let refusal = match ended.stop {
        Stop::Refusal(reason) => Some(reason),
        Stop::EndTurn | Stop::MaxTurnRequests | Stop::Cancelled => None,
    };
    Ok(Outcome {
        stop,
        refusal,
        report: ended.report,
    })
}

/// The crate's session observer over one host.
struct Adapter<'h> {
    /// Who answers.
    host: &'h mut dyn Host,
    /// The diff the session offered, held for the hand-off.
    diff: String,
}

impl<'h> Adapter<'h> {
    /// An adapter over `host` holding no diff yet.
    fn new(host: &'h mut dyn Host) -> Self {
        Self {
            host,
            diff: String::new(),
        }
    }
}

impl Observer for Adapter<'_> {
    fn review(&mut self, summary: &[String]) -> Handoff {
        if self.host.apply(&self.diff, summary) {
            Handoff::Apply
        } else {
            Handoff::Discard
        }
    }

    fn diff(&mut self, text: &str) {
        self.diff.clear();
        let end = text.floor_char_boundary(MAX_DIFF_BYTES);
        if let Some(head) = text.get(..end) {
            self.diff.push_str(head);
        }
    }

    fn handed(&mut self, line: &str, applied: bool) {
        self.host.event(Event::Handed { line, applied });
    }

    fn approve(&mut self, step: usize, command: &str) -> Approval {
        if self.host.approve(step, command) {
            Approval::Run
        } else {
            Approval::Decline
        }
    }

    fn started(&mut self, step: usize, command: &str) {
        self.host.event(Event::Started { step, command });
    }

    fn finished(&mut self, step: usize, observation: &str, passed: bool) {
        self.host.event(Event::Finished {
            step,
            observation,
            passed,
        });
    }

    fn message(&mut self, text: &str) {
        self.host.event(Event::Message(text));
    }

    fn drafted(&mut self, text: &str) {
        self.host.event(Event::Drafted(text));
    }

    fn cancelled(&self) -> bool {
        self.host.cancelled()
    }
}

#[cfg(test)]
#[path = "sim_embed.rs"]
mod sim;
