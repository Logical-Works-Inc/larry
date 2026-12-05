//! An isolated terminal session (larry#243, ADR 0046): the model's commands run in a
//! confined copy of the person's folder, and the folder changes only when the person
//! reads the diff and says yes.
//!
//! The chain is `run_session` -> [`Island::open`] (snapshot the folder into
//! `<state>/ws/<task_id>`, confine it, prove the confinement holds on this host) ->
//! each command through `run_command` with `Place::Confined` -> [`Island::hand_off`]
//! (the sealed diff, the person's answer, `git apply` of that same diff). A session
//! on a host with no confinement, or whose policy forbids sessions, starts nothing.
//! Source: the reference-monitor rule that the person's yes is the only way a change
//! crosses the boundary, and the isolation lines of ADR 0046.

use std::collections::BTreeSet;
use std::path::Path;

use crate::contracts::authority::Scope;
use lgwks_std::json::{Value, json};

use super::ContainerProof;
use super::ExecError;
use super::Settings;
use super::confine::{Confine, Platform, Reach, supported};
use super::gate;
use super::run::Place;
use super::session::{Handoff, Observer};
use super::workspace::{Diff, Workspace, summary};
use crate::faults::Fault;

/// What the policy refusal tells a person whose commands would run on the host.
const HOST_REFUSED: &str = "model commands are off: LARRY_POLICY must name model.command and net.egress to run them on this host";

/// What the policy refusal tells a person whose commands would run in a workspace copy.
const POLICY_REFUSED: &str = "the policy does not allow a session: LARRY_POLICY must allow file.read, file.write, process.spawn, model.invoke and net.egress";

/// Where a session's commands run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Isolation {
    /// On the host, in the directory itself: only where a container proves that
    /// something outside Larry isolates them (`larry acp`, larry#507) and the
    /// operator names `model.command` (larry#93).
    Host,
    /// In a copy of the folder that the kernel confines each command to (larry#243).
    Workspace(Platform),
}

impl Isolation {
    /// Confinement on the platform this binary was built for.
    pub(crate) const fn workspace() -> Self {
        Self::Workspace(Platform::host())
    }

    /// What a session with no person at this host runs under (`larry acp`,
    /// larry#507): the host only where `proof` shows a container, else a
    /// confined copy.
    pub(crate) const fn proven(proof: Option<ContainerProof>) -> Self {
        match proof {
            Some(_) => Self::Host,
            None => Self::workspace(),
        }
    }

    /// The scopes the gate requires of a session under this isolation.
    pub(crate) fn required(self) -> BTreeSet<Scope> {
        match self {
            Self::Host => gate::session_scopes(),
            Self::Workspace(_) => gate::isolated_scopes(),
        }
    }

    /// The mode's name in a report.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Workspace(_) => "workspace",
        }
    }

    /// The refusal that would stop a session before it starts, or `None`: the policy
    /// lacks a scope this isolation requires, or the host cannot confine.
    pub(crate) fn blocked(self, settings: &Settings) -> Option<String> {
        if !self.required().is_subset(&settings.policy) {
            return Some(String::from(match self {
                Self::Host => HOST_REFUSED,
                Self::Workspace(_) => POLICY_REFUSED,
            }));
        }
        match self {
            Self::Host => None,
            Self::Workspace(platform) => supported(platform).err().map(|cause| cause.to_string()),
        }
    }

    /// Whether this isolation can start on this host, as the typed refusal.
    pub(crate) fn check(self) -> Result<(), ExecError> {
        match self {
            Self::Host => Ok(()),
            Self::Workspace(platform) => supported(platform).map_err(ExecError::Confine),
        }
    }
}

/// The confinement of `workspace`'s tree on `platform`, for a session and a one-shot
/// run alike: its scratch directory is made beside the tree, so a command's scratch
/// files never enter the diff, `network` says whether the task holds a network grant
/// (larry#498), and the host proves it enforces the confinement before anything runs there
/// (larry#243).
pub(super) fn confine_over(
    platform: Platform,
    settings: &Settings,
    workspace: &Workspace,
    network: bool,
) -> Result<Confine, ExecError> {
    let scratch = workspace.scratch();
    std::fs::create_dir_all(&scratch).map_err(ExecError::Workspace)?;
    let reach = Reach {
        path_env: &settings.path,
        home: settings.home.as_deref(),
        network,
        key: settings.host_key()?.file(),
    };
    let confine = Confine::new(
        platform,
        &settings.state_dir,
        workspace.path(),
        &scratch,
        reach,
    )
    .map_err(ExecError::Confine)?;
    confine.probe(&settings.path).map_err(ExecError::Confine)?;
    Ok(confine)
}

/// What became of the change a session made, as the report names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Outcome {
    /// There was nothing to offer: the session did not end by its own `done`, or it changed nothing.
    None,
    /// The person said yes and the change is in their folder.
    Applied,
    /// The person said no; their folder is as it was.
    Discarded,
    /// The change could not be offered or applied; their folder is as it was.
    Failed,
}

impl Outcome {
    /// The outcome's name in a report.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Applied => "applied",
            Self::Discarded => "discarded",
            Self::Failed => "failed",
        }
    }
}

/// One session's workspace copy and the confinement its commands run under.
pub(crate) struct Island {
    /// The copy, removed when the island is dropped.
    workspace: Workspace,
    /// The confinement every command runs behind.
    confine: Confine,
    /// The base commit's id, taken before any command ran: the diff is against it.
    base: String,
    /// The platform the confinement is for.
    platform: Platform,
    /// Entries the snapshot copied.
    files: usize,
    /// Content bytes the snapshot copied.
    bytes: u64,
}

impl Island {
    /// Copies the folder `origin` into the workspace named `task_id`, confines it, and
    /// proves on this host that a write beside it is refused, before any model call.
    /// The folder is only read.
    pub(crate) fn open(
        platform: Platform,
        settings: &Settings,
        task_id: &str,
        origin: &Path,
    ) -> Result<Island, ExecError> {
        let (mut workspace, copied) =
            Workspace::snapshot(&settings.state_dir, origin, task_id, &settings.path)?;
        workspace.faults = settings.faults().clone();
        // A session asks the person per command and holds no network grant (larry#498).
        let confine = confine_over(platform, settings, &workspace, false)?;
        let base = workspace.head()?;
        Ok(Island {
            workspace,
            confine,
            base,
            platform,
            files: copied.files,
            bytes: copied.bytes,
        })
    }

    /// Where the session's commands run.
    pub(crate) fn place(&self) -> Place<'_> {
        Place::Confined(&self.confine)
    }

    /// The change the commands made: the sealed diff against the base copy, `None` when
    /// the commands destroyed the work tree.
    pub(crate) fn diff(&self) -> Result<Option<Diff>, ExecError> {
        self.workspace.diff(&self.base)
    }

    /// The base commit the session's change is against.
    pub(crate) fn base(&self) -> &str {
        &self.base
    }

    /// The git tree the copy holds now, `None` once the commands removed it (larry#886).
    pub(crate) fn tree_id(&self) -> Result<Option<String>, ExecError> {
        self.workspace.tree_id()
    }

    /// The report's `session.isolation` member.
    pub(crate) fn describe(&self) -> Value {
        json!({
            "mode": "workspace",
            "platform": self.platform.name(),
            "files": self.files,
            "bytes": self.bytes,
        })
    }

    /// [`proposed`]s the change the commands made, `None` when they destroyed the work tree:
    /// the diff the person said yes to, else the outcome already settled.
    pub(super) fn proposed<'diff>(
        &self,
        diff: Option<&'diff Diff>,
        observer: &mut dyn Observer,
    ) -> Result<&'diff Diff, Outcome> {
        let Some(diff) = diff else {
            // The commands removed the work tree: the person and the host are told, never
            // that there was nothing to hand over (larry#515).
            self.workspace.faults.emit(Fault::TreeGone);
            observer.handed(
                "the commands removed the work tree, so no change can be offered; your folder is unchanged",
                false,
            );
            return Err(Outcome::Failed);
        };
        proposed(diff, observer).map(|()| diff)
    }

    /// Applies exactly `diff`, which the person said yes to, to `origin`.
    pub(super) fn apply(&self, origin: &Path, diff: &Diff, observer: &mut dyn Observer) -> Outcome {
        applied(&self.workspace, origin, diff, observer)
    }

    /// The review and the apply as one call, as the sims of the hand-off drive them; a
    /// session runs the apply as its own effect (larry#771).
    #[cfg(test)]
    pub(crate) fn hand_off(
        &self,
        origin: &Path,
        diff: Option<&Diff>,
        observer: &mut dyn Observer,
    ) -> Outcome {
        match self.proposed(diff, observer) {
            Ok(yes) => self.apply(origin, yes, observer),
            Err(settled) => settled,
        }
    }
}

/// Shows the person `diff`, made in `workspace`, and applies exactly it to `origin` only on
/// their yes: the one way a change crosses into their folder. A change that is empty is not
/// offered; one past the review bound is offered with its first 1 MiB and its whole size, and
/// a yes applies all of it, as Claude Code and Codex leave a folder (ADR 0251).
pub(super) fn offer(
    workspace: &Workspace,
    origin: &Path,
    diff: &Diff,
    observer: &mut dyn Observer,
) -> Outcome {
    match proposed(diff, observer) {
        Ok(()) => applied(workspace, origin, diff, observer),
        Err(settled) => settled,
    }
}

/// Shows the person `diff` and asks: `Ok` on their yes, else the outcome already settled.
fn proposed(diff: &Diff, observer: &mut dyn Observer) -> Result<(), Outcome> {
    if diff.text.trim().is_empty() {
        return Err(Outcome::None);
    }
    observer.diff(&diff.text);
    let mut lines = summary(diff);
    if diff.truncated {
        lines.push(format!(
            "the change is {} bytes; shown are its first 1 MiB, and a yes applies all of it",
            diff.bytes
        ));
    }
    match observer.review(&lines) {
        Handoff::Discard => {
            observer.handed("discarded; your folder is unchanged", false);
            Err(Outcome::Discarded)
        }
        Handoff::Apply => Ok(()),
    }
}

/// Applies `diff` to `origin` and says what became of it.
fn applied(
    workspace: &Workspace,
    origin: &Path,
    diff: &Diff,
    observer: &mut dyn Observer,
) -> Outcome {
    match workspace.apply(origin, diff) {
        Ok(()) => {
            observer.handed("applied to your folder", true);
            Outcome::Applied
        }
        Err(fault) => {
            observer.handed(
                &format!("not applied: {fault}; your folder is unchanged"),
                false,
            );
            Outcome::Failed
        }
    }
}

/// Seeded simulations of an isolated session against a hostile model.
#[cfg(test)]
#[path = "sim_island.rs"]
mod sim;
