//! The start of a command: held, recorded, then released (larry#645). The child is
//! a shell that execs the command only after it reads the release word on its standard input,
//! and the word is written only once the command's group is in the ledger, so a kill -9 of the
//! executor before the record closes that pipe and nothing of the command ever runs. It is the
//! estate's own gate rule (`lgwks_runtime` INV-BOT-176); the supervisor that carries it returns no
//! output stream, so the executor holds its own child until logicalworks-crates#1172 gives the
//! gate a door of its own. Before it becomes the command, the shell sets the tenant's rlimits
//! on itself with `ulimit` (larry#499), which every process the command starts inherits and
//! none may raise; and while it is held, it joins its cgroup (`cgroup`).

use std::io::{self, Write as _};
use std::process::{Child, ChildStdin, Command, Stdio};

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::json::Value;
use lgwks_std::process::{ProcessIdentity, identify_process};

use super::{ExecError, Ledger, abandon, spawn_failure};
use crate::executor::cgroup::{self, Admitted};
use crate::executor::rlimit::{CommandLimits, holds_space_and_time};
use crate::executor::system_tool::installed;

/// dash hands the command the environment it was given, on Linux and macOS alike.
const DASH: &str = "dash";

/// The shell that is the gate on a host without dash.
const SH: &str = "sh";

/// Reads the release word, sets the six limit words of `CommandLimits::gate_words` and only
/// then becomes what it was held to run. End of file, a torn word or any other word runs
/// nothing (exit 99), and a limit the shell could not set runs nothing either (exit 98): `cap`
/// accepts a refused `ulimit` only when the host's hard limit is already at or under the value.
/// Processes are set last, after the last fork. The names a stand-in shell would add to the
/// environment are dropped.
const GATE: &str = "IFS= read -r word && [ \"$word\" = go ] || exit 99; \
    cap() { ulimit \"$1\" \"$2\" 2>/dev/null && return 0; \
    h=$(ulimit -H \"$1\" 2>/dev/null) && [ \"$h\" != unlimited ] && [ \"$h\" -le \"$2\" ]; }; \
    { [ \"$1\" = - ] || { ulimit -S -t \"$1\" && ulimit -H -t \"$2\"; } 2>/dev/null || cap -t \"$1\"; } && \
    cap -f \"$3\" && cap -n \"$4\" && { [ \"$5\" = - ] || cap -v \"$5\"; } && \
    { cap -u \"$6\" || cap -p \"$6\"; } || \
    { echo 'larry: a command limit could not be set' >&2; exit 98; }; \
    shift 6; unset PWD OLDPWD SHLVL h word; exec \"$@\"";

/// What follows the gate of a command: its own standard input is empty. A server has none, and
/// reads on from the gate's pipe (larry#685).
const NO_INPUT: &str = " </dev/null";

/// The name the gate shell carries as its `$0`.
const NAME: &str = "larry-gate";

/// The one line that lets a held command run.
const RELEASE: &[u8] = b"go\n";

/// The command that runs `launch` held behind the gate, under `limits` once released. Its
/// standard input is the gate; `keeps_input` hands the rest of that pipe to what is launched. The
/// gate shell is dash, else sh, as [`installed`]; with neither the command does not start.
pub(super) fn held(
    launch: &[String],
    keeps_input: bool,
    limits: CommandLimits,
) -> io::Result<Command> {
    let Some(shell) = installed(DASH).or_else(|| installed(SH)) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no system dash or sh to gate the command",
        ));
    };
    let rest = if keeps_input { "" } else { NO_INPUT };
    let mut command = Command::new(shell);
    command
        .args(["-c", &format!("{GATE}{rest}"), NAME])
        .args(limits.gate_words(holds_space_and_time()))
        .args(launch)
        .stdin(Stdio::piped());
    Ok(command)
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

/// Identifies the held leader of `pgid`, records it in the ledger under `tenant` and `task_id`,
/// puts it in its cgroup and only then lets it run, returning its identity, the gate's pipe and
/// its cgroup. A leader that cannot be identified, recorded or released is killed with its group,
/// so what it was held to run never runs; the row of one that could not be released names a dead
/// group, which the next start's reap drops, and its cgroup is removed.
pub(super) fn track(
    clock: &Clock,
    child: &mut Child,
    pgid: i32,
    program: &str,
    (ledger, tenant, task_id, limits): (&Ledger, &str, &str, CommandLimits),
) -> Result<(ProcessIdentity, ChildStdin, Admitted), ExecError> {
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
    if let Err(error) = ledger.insert(tenant, task_id, &identity) {
        return Err(abandon(clock, child, pgid, error));
    }
    let admitted = cgroup::admit(pgid, limits);
    match release(child) {
        Ok(gate) => Ok((identity, gate, admitted)),
        Err(source) => {
            let error = abandon(clock, child, pgid, spawn_failure(program, source));
            // The leader is dead, so the slice empties and goes; one that stays is named.
            let left = admitted.close(clock, limits).report;
            match left.get("left").and_then(Value::as_str) {
                Some(why) => Err(ExecError::cleanup(
                    error,
                    "the command's cgroup could not be removed",
                    ExecError::Reap(io::Error::other(why.to_owned())),
                )),
                None => Err(error),
            }
        }
    }
}

/// Seeded simulations of the gate.
#[cfg(test)]
#[path = "sim_hold.rs"]
mod sim;
