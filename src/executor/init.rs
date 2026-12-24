//! `/init` (larry#684): Larry reads a folder and proposes its `AGENTS.md` as a diff. No model
//! is called and no command of the folder runs.
//!
//! The chain is [`run_init`] -> the admission gate (`file.read` and `file.write`) ->
//! [`Workspace::snapshot`] -> [`scaffold`] over the copy -> the write in the copy -> the
//! sealed diff -> `island::offer`, the one way a change reaches the folder (larry#243): the
//! person's yes, then `git apply` of that digest-checked diff. A refusal is sealed in the
//! report as `denied`, and the folder is as it was.

use std::collections::BTreeSet;
use std::path::Path;

use crate::contracts::authority::Scope;
use lgwks_std::json::{self, json};

use super::gate::{self, Subject};
use super::identity::fresh_id;
use super::island::{Outcome, offer};
use super::session::{Ended, Observer, Stop, check, denial};
use super::workspace::{Diff, Workspace, report_members};
use super::{ExecError, Report, Settings, digest_hex};
use scaffold::{FILE, ScaffoldError, scaffold};

mod scaffold;

/// What the person is told when `AGENTS.md` lacks none of the sections.
const NOTHING_TO_ADD: &str = "Nothing to add: AGENTS.md has every section /init writes.";

/// What one admitted `/init` came to.
struct Proposed {
    /// Why it ended.
    stop: Stop,
    /// Why nothing was proposed, when something refused it.
    denied: Vec<String>,
    /// What became of the change.
    outcome: Outcome,
    /// The change, when one was made.
    diff: Option<Diff>,
    /// What the person is told once the copy is gone, so no fault of its removal (larry#515)
    /// follows it: a frame keeps the last line it is told.
    say: Option<String>,
}

impl Proposed {
    /// An `/init` that ended with nothing to offer.
    const fn unchanged() -> Self {
        Self {
            stop: Stop::EndTurn,
            denied: Vec::new(),
            outcome: Outcome::None,
            diff: None,
            say: None,
        }
    }
}

/// The refusal `cause`, for the person and for the report.
fn refused(cause: &ScaffoldError) -> Proposed {
    let line = cause.to_string();
    Proposed {
        denied: vec![format!("init: {line}")],
        say: Some(line.clone()),
        stop: Stop::Refusal(line),
        ..Proposed::unchanged()
    }
}

/// Copies the folder `origin`, writes the proposed `AGENTS.md` in the copy and offers the
/// difference to the person.
fn propose(
    origin: &Path,
    settings: &Settings,
    task_id: &str,
    observer: &mut dyn Observer,
) -> Result<Proposed, ExecError> {
    let (mut workspace, _) =
        Workspace::snapshot(&settings.state_dir, origin, task_id, &settings.path)?;
    workspace.report_to(settings.faults());
    let base = workspace.head()?;
    let seen = workspace.seen(origin)?;
    let tracked = workspace.tracked(origin)?;
    let proposed = match scaffold(origin, workspace.path(), &seen, &tracked) {
        Ok(proposed) => proposed,
        Err(cause) => return Ok(refused(&cause)),
    };
    let notes = proposed.notes.join(" ");
    let Some(text) = proposed.proposal else {
        // One line: the frame keeps the last one it is told.
        let line = format!("{NOTHING_TO_ADD} {notes}").trim_end().to_owned();
        return Ok(Proposed {
            say: Some(line),
            ..Proposed::unchanged()
        });
    };
    // `scaffold` refused a link at this name, so the write stays in the copy.
    std::fs::write(workspace.path().join(FILE), text).map_err(ExecError::Workspace)?;
    // A change git does not show is a file its ignore rules hide.
    let Some(diff) = workspace
        .diff(&base)?
        .filter(|diff| !diff.text.trim().is_empty())
    else {
        return Ok(refused(&ScaffoldError::Ignored(String::from(FILE))));
    };
    let outcome = offer(&workspace, origin, &diff, observer);
    Ok(Proposed {
        stop: if observer.cancelled() {
            Stop::Cancelled
        } else {
            Stop::EndTurn
        },
        outcome,
        diff: Some(diff),
        say: (!notes.is_empty()).then_some(notes),
        ..Proposed::unchanged()
    })
}

/// Runs `/init` in `cwd`, reporting through `observer`. A refusal by the gate seals a report
/// that read nothing.
///
/// # Errors
///
/// [`ExecError`] for a folder that is not allowed or cannot be copied, and for a fault of
/// the ledger, git or the state directory.
pub(crate) fn run_init(
    cwd: &Path,
    settings: &Settings,
    observer: &mut dyn Observer,
) -> Result<Ended, ExecError> {
    check("/init", cwd).map_err(ExecError::Session)?;
    let prepared = super::prepared::prepare(settings)?;
    let repository = prepared.ledger.authorized_repo(
        prepared.tenant_text.as_str(),
        settings.state_dir(),
        cwd,
        settings.is_local(),
    )?;
    let document = json::to_vec(&json!({"init": {"cwd": repository.to_string_lossy()}}))
        .map_err(|cause| ExecError::Gate(cause.into()))?;
    let task_id = fresh_id()?;
    let task_digest = digest_hex(&document);
    let subject = Subject {
        required: BTreeSet::from([Scope::FileRead, Scope::FileWrite]),
        path: &repository,
        bytes: &document,
    };
    let seal = super::Seal {
        id: prepared.seal_id,
        key: &prepared.seal_key,
    };
    let mut stop = None;
    let report = gate::admit_and_run(
        subject,
        settings,
        &task_id,
        &task_digest,
        prepared.tenant,
        seal,
        || {
            let done = propose(&repository, settings, &task_id, &mut *observer)?;
            if let Some(line) = done.say.as_deref() {
                observer.message(line);
            }
            let mut body = json!({
                "task_id": task_id,
                "task_digest": task_digest,
                "results": [],
                "changes": [],
                "denied": done.denied,
                "session": {
                    "kind": "init",
                    "stop": done.stop.name(),
                    "commands": 0,
                    "declined": 0,
                    "interrupted": 0,
                    "handoff": done.outcome.name(),
                },
            });
            if let Some(object) = body.as_object_mut() {
                for (name, member) in report_members(done.diff) {
                    object.insert(name.to_owned(), member);
                }
            }
            stop = Some(done.stop);
            Ok(Report::sealed(body, &prepared.seal_key, prepared.seal_id))
        },
    )?;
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

/// Seeded simulations of the run over real folders.
#[cfg(all(test, unix))]
#[path = "sim_init.rs"]
mod sim;
