//! `larry task`: the checkpoint each session leaves before every step (larry#886, part 1 of
//! larry#302). `larry task` lists them, newest first; `larry task <task_id>` shows one whole.

use std::ffi::OsString;
use std::process::ExitCode;

use lgwks_larry::executor::{ExecError, process_env, task_checkpoint, task_checkpoints};
use lgwks_macros::Error;

use super::{Refusal, print_line, ran};

/// Why `larry task` printed nothing.
#[derive(Debug, Error)]
enum TaskCli {
    /// The environment, the state directory or the store refused.
    #[error("task: {0}")]
    Exec(#[source] ExecError),
    /// The selected tenant holds no checkpoint of that id.
    #[error("task: no checkpoint: this tenant holds none for task {task_id:?}")]
    NoCheckpoint {
        /// The id asked for.
        task_id: String,
    },
}

/// `larry task` lists the selected tenant's checkpoints; `larry task <task_id>` shows one.
/// Any other shape is refused.
pub(super) fn task_run(rest: &[OsString]) -> Result<ExitCode, Refusal> {
    match *rest {
        [] => ran("", listed()),
        [ref task_id] => ran("", shown(task_id.to_str().ok_or(Refusal::Unknown)?)),
        _ => Err(Refusal::Unknown),
    }
}

/// Prints the selected tenant's checkpoints as JSON.
fn listed() -> Result<(), TaskCli> {
    process_env()
        .and_then(task_checkpoints)
        .and_then(|held| print_line(&lgwks_std::json::json!({ "checkpoints": held })))
        .map_err(TaskCli::Exec)
}

/// Prints the checkpoint of `task_id` as JSON.
fn shown(task_id: &str) -> Result<(), TaskCli> {
    let held = process_env()
        .and_then(|read| task_checkpoint(read, task_id))
        .map_err(TaskCli::Exec)?;
    let Some(held) = held else {
        return Err(TaskCli::NoCheckpoint {
            task_id: task_id.to_owned(),
        });
    };
    print_line(&held).map_err(TaskCli::Exec)
}
