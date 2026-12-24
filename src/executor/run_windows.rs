//! The command path on Windows: nothing starts (larry#962, ADR 0270). A command needs a group
//! that dies with it and a kernel that confines it, and Larry has neither there yet, so each door
//! answers the typed refusal. Compiled into every host's tests, so its answer is tested off Windows.

use std::io;
use std::marker::PhantomData;
use std::path::Path;
use std::process::{ChildStdin, Command, ExitStatus};
use std::time::Duration;

use lgwks_runtime::kernel::clock::Clock;

use super::command::{CommandResult, Owner, Place, Stop, StreamCallback};
use super::confine::Platform;
use super::rlimit::CommandLimits;
use super::{ExecError, Ledger};

/// What one command's owner would hold over it: with nothing started, nothing is held.
#[derive(Clone, Copy)]
pub(crate) struct RunHooks<'a>(PhantomData<&'a ()>);

impl<'a> RunHooks<'a> {
    /// Takes what the Unix path takes, so its callers read the same on every platform.
    pub(crate) const fn new(
        _cancelled: &'a dyn Fn() -> bool,
        _stream: Option<&'a StreamCallback>,
        _limits: CommandLimits,
        _tenant: &'a str,
    ) -> Self {
        Self(PhantomData)
    }
}

/// The refusal of `program`, which would have run in `directory`.
fn refused(program: &str, directory: &Path) -> ExecError {
    ExecError::NotStarted {
        program: program.to_owned(),
        directory: directory.to_path_buf(),
        platform: Platform::Windows.name(),
    }
}

/// The refusal of `argv`, wherever it was to run.
fn refused_in(argv: &[String], place: Place<'_>) -> ExecError {
    let directory = match place {
        Place::Open(directory) | Place::Server(directory) => directory,
        Place::Confined(confine) => confine.tree(),
    };
    refused(argv.first().map_or("", String::as_str), directory)
}

/// Refuses `argv`, wherever it was to run.
///
/// # Errors
///
/// [`ExecError::NotStarted`], always.
pub(crate) fn run_command(
    argv: &[String],
    place: Place<'_>,
    _path_env: &str,
    _timeout: Duration,
    _ledger: &Ledger,
    _task_id: &str,
    _hooks: RunHooks<'_>,
) -> Result<CommandResult, ExecError> {
    Err(refused_in(argv, place))
}

/// Refuses the executor's own git, which would have filled the run's workspace.
///
/// # Errors
///
/// [`ExecError::NotStarted`], always.
pub(super) fn status_until(
    _command: &Command,
    argv0: &str,
    owner: Owner<'_>,
    _stop: Stop<'_>,
) -> Result<ExitStatus, ExecError> {
    Err(refused(argv0, &owner.state.join("ws").join(owner.task_id)))
}

/// Refuses an MCP server; `talk` is never called.
///
/// # Errors
///
/// [`ExecError::NotStarted`], always.
pub(super) fn with_server<T>(
    argv: &[String],
    (home, _path_env): (&Path, &str),
    _owner: (&Clock, &Ledger, &str, &str, CommandLimits),
    _talk: impl FnOnce(ChildStdin, io::Empty) -> T,
) -> Result<T, ExecError> {
    Err(refused_in(argv, Place::Server(home)))
}

/// Whether the group behind `still_there` is gone. Larry leaves no group on Windows, so it asks
/// once: a record that says otherwise is kept, never waited on.
pub(super) fn await_gone<E>(
    _clock: &Clock,
    mut still_there: impl FnMut() -> Result<bool, E>,
) -> Result<bool, E> {
    still_there().map(|there| !there)
}

/// The refusals, on every host.
#[cfg(test)]
#[path = "sim_run_windows.rs"]
mod sim;
