//! `larry withdraw`: a person stops a running task from outside it (larry#772, ADR 0221).

use std::ffi::OsString;
use std::process::ExitCode;

use lgwks_larry::executor::{ExecError, process_env, running_tasks, withdraw_task};
use lgwks_macros::Error;

use super::{Refusal, print_line, ran};

/// Why a withdrawal did nothing.
#[derive(Debug, Error)]
enum WithdrawCli {
    /// The environment, the state directory or the store refused.
    #[error("withdraw: {0}")]
    Exec(#[source] ExecError),
    /// The selected tenant runs no task of that id.
    #[error("withdraw: not running: this tenant has no running task {task_id:?}")]
    NotRunning {
        /// The id asked for.
        task_id: String,
    },
}

/// `larry withdraw` lists the selected tenant's running tasks; `larry withdraw <task_id>`
/// withdraws one. Any other shape is refused.
pub(super) fn withdraw_run(rest: &[OsString]) -> Result<ExitCode, Refusal> {
    match *rest {
        [] => ran("", listed()),
        [ref task_id] => ran("", withdrawn(task_id.to_str().ok_or(Refusal::Unknown)?)),
        _ => Err(Refusal::Unknown),
    }
}

/// Prints the selected tenant's running tasks as JSON.
fn listed() -> Result<(), WithdrawCli> {
    process_env()
        .and_then(running_tasks)
        .and_then(|running| print_line(&lgwks_std::json::json!({"running": running})))
        .map_err(WithdrawCli::Exec)
}

/// Withdraws `task_id` and says so as JSON.
fn withdrawn(task_id: &str) -> Result<(), WithdrawCli> {
    let marked = process_env()
        .and_then(|read| withdraw_task(read, task_id))
        .map_err(WithdrawCli::Exec)?;
    if !marked {
        return Err(WithdrawCli::NotRunning {
            task_id: task_id.to_owned(),
        });
    }
    print_line(&lgwks_std::json::json!({"withdrawn": task_id})).map_err(WithdrawCli::Exec)
}
