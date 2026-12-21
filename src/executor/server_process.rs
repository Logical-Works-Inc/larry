//! One MCP server's process (larry#685): started behind the start gate with its
//! standard input kept, under the tenant's limits (larry#499), its group in the ledger like a
//! command's, and killed with that group once it has been heard.

use std::io;
// The parent module refuses to build off Unix: a server needs its own process group.
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{ChildStdin, Stdio};

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::json::Value;

use super::{
    Place, await_group_gone, capture_pair, command_for, discard, settle_group, spawn_failure, track,
};
use crate::executor::rlimit::CommandLimits;
use crate::executor::{ExecError, Ledger};

/// Starts `argv` in `home` with PATH, HOME and LANG alone, under `limits` and, where the host
/// delegates one, in a cgroup of its own, records its group under `tenant`, hands `talk` its
/// input and its output, whose reads time out, then kills its group, whatever `talk` returned.
/// Its standard error is dropped.
///
/// # Errors
///
/// [`ExecError`] when the program cannot be started or recorded, or its group or cgroup cannot
/// be ended; a row left behind is reaped by the next start.
pub(in crate::executor) fn with_server<T>(
    argv: &[String],
    (home, path_env): (&Path, &str),
    (clock, ledger, tenant, task_id, limits): (&Clock, &Ledger, &str, &str, CommandLimits),
    talk: impl FnOnce(ChildStdin, UnixStream) -> T,
) -> Result<T, ExecError> {
    let (mut command, program) = command_for(argv, Place::Server(home), path_env, limits)?;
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
    let owner = (ledger, tenant, task_id, limits);
    let (identity, input, admitted) = track(clock, &mut child, pgid, &program, owner)?;
    let said = talk(input, output);
    // The leader first: before `setsid` has made its group there is no group to signal. It is
    // reaped before its group is signalled: Darwin refuses a group of zombies with `EPERM`,
    // and nothing else here would reap it (larry#131). Members left keep the group's id.
    let ended = child
        .kill()
        .and_then(|()| child.wait())
        .map_err(ExecError::Reap)
        .and_then(|_status| settle_group(clock, pgid))
        .and_then(|()| await_group_gone(clock, pgid));
    // The cgroup is closed on every path, a failed end included (larry#499).
    let slice = admitted.close(clock, limits).report;
    ended?;
    ledger.remove(&identity)?;
    match slice.get("left").and_then(Value::as_str) {
        Some(why) => Err(ExecError::Reap(io::Error::other(why.to_owned()))),
        None => Ok(said),
    }
}
