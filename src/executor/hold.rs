//! The start of a command: held, recorded, then released (larry#645). The child is
//! a shell that execs the command only after it reads the release word on its standard input,
//! and the word is written only once the command's group is in the ledger, so a kill -9 of the
//! executor before the record closes that pipe and nothing of the command ever runs. It is the
//! estate's own gate rule (`lgwks_bot` INV-BOT-176); the supervisor that carries it returns no
//! output stream, so the executor holds its own child until logicalworks-crates#1172 gives the
//! gate a door of its own.

use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

use lgwks_bot::kernel::clock::Clock;
use lgwks_std::process::{ProcessIdentity, identify_process};

use super::{ExecError, Ledger, abandon, spawn_failure};

/// dash hands the command the environment it was given, on Linux and macOS alike.
const DASH: &str = "/bin/dash";

/// The shell that is the gate on a host without dash.
const SH: &str = "/bin/sh";

/// Reads the release word and only then becomes the command. End of file, a torn word or any
/// other word runs nothing. The names a stand-in shell would add to the environment are dropped.
const GATE: &str = "IFS= read -r word && [ \"$word\" = go ] || exit 99; \
                    unset PWD OLDPWD SHLVL; exec \"$@\"";

/// What follows the gate of a command: its own standard input is empty. A server has none, and
/// reads on from the gate's pipe (larry#685).
const NO_INPUT: &str = " </dev/null";

/// The name the gate shell carries as its `$0`.
const NAME: &str = "larry-gate";

/// The one line that lets a held command run.
const RELEASE: &[u8] = b"go\n";

/// The command that runs `launch` held behind the gate. Its standard input is the gate;
/// `keeps_input` hands the rest of that pipe to what is launched.
pub(super) fn held(launch: &[String], keeps_input: bool) -> Command {
    let shell = if Path::new(DASH).is_file() { DASH } else { SH };
    let rest = if keeps_input { "" } else { NO_INPUT };
    let mut command = Command::new(shell);
    command
        .args(["-c", &format!("{GATE}{rest}"), NAME])
        .args(launch)
        .stdin(Stdio::piped());
    command
}

/// Lets the held `child` run and returns the gate's pipe, which closes when dropped.
fn release(child: &mut Child) -> io::Result<ChildStdin> {
    let mut gate = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("the command has no start gate left"))?;
    gate.write_all(RELEASE)?;
    Ok(gate)
}

/// Identifies the held leader of `pgid`, records it in the ledger under `task_id` and only then
/// lets it run, returning its identity and the gate's pipe. A leader that cannot be identified, recorded or released is killed with its
/// group, so what it was held to run never runs; the row of one that could not be released
/// names a dead group, which the next start's reap drops.
pub(super) fn track(
    clock: &Clock,
    child: &mut Child,
    pgid: i32,
    program: &str,
    (ledger, task_id): (&Ledger, &str),
) -> Result<(ProcessIdentity, ChildStdin), ExecError> {
    let identity = match identify_process(pgid) {
        Ok(Some(identity)) => identity,
        Ok(None) => {
            let vanished = io::Error::other("the child vanished before it was identified");
            return Err(abandon(
                clock,
                child,
                pgid,
                spawn_failure(program, vanished),
            ));
        }
        Err(source) => {
            return Err(abandon(clock, child, pgid, spawn_failure(program, source)));
        }
    };
    let started = ledger
        .insert(task_id, &identity)
        .and_then(|()| release(child).map_err(|source| spawn_failure(program, source)));
    match started {
        Ok(gate) => Ok((identity, gate)),
        Err(error) => Err(abandon(clock, child, pgid, error)),
    }
}

/// Seeded simulations of the gate.
#[cfg(test)]
#[path = "sim_hold.rs"]
mod sim;
