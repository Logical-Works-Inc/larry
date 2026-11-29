//! One MCP server's process (larry#685): started behind the start gate with its
//! standard input kept, its group in the ledger like a command's, and killed with that group
//! once it has been heard.

use std::io;
// The parent module refuses to build off Unix: a server needs its own process group.
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{ChildStdin, Stdio};

use lgwks_bot::kernel::clock::Clock;

use super::{
    Place, await_group_gone, capture_pair, command_for, discard, settle_group, spawn_failure, track,
};
use crate::executor::{ExecError, Ledger};

/// Starts `argv` in `home` with PATH, HOME and LANG alone, hands `talk` its input and its
/// output, whose reads time out, then kills its group, whatever `talk` returned. Its standard
/// error is dropped.
///
/// # Errors
///
/// [`ExecError`] when the program cannot be started or recorded, or its group cannot be ended;
/// a row left behind is reaped by the next start.
pub(in crate::executor) fn with_server<T>(
    argv: &[String],
    (home, path_env): (&Path, &str),
    (clock, ledger, task_id): (&Clock, &Ledger, &str),
    talk: impl FnOnce(ChildStdin, UnixStream) -> T,
) -> Result<T, ExecError> {
    let (mut command, program) = command_for(argv, Place::Server(home), path_env)?;
    let (output, writer) = capture_pair(&program)?;
    command
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null());
    let spawned = command.spawn();
    // The parent's copy of the server's end would keep its output open past its exit.
    drop(command);
    let mut child = spawned.map_err(|source| spawn_failure(&program, source))?;
    let pgid = match i32::try_from(child.id()) {
        Ok(pid) => pid,
        Err(error) => {
            let refusal = spawn_failure(&program, io::Error::other(error));
            return Err(discard(&mut child, refusal));
        }
    };
    let (identity, input) = track(clock, &mut child, pgid, &program, (ledger, task_id))?;
    let said = talk(input, output);
    // The leader first: before `setsid` has made its group there is no group to signal.
    child.kill().map_err(ExecError::Reap)?;
    settle_group(clock, pgid)?;
    child.wait().map_err(ExecError::Reap)?;
    await_group_gone(clock, pgid)?;
    ledger.remove(&identity)?;
    Ok(said)
}
