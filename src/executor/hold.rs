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
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::json::Value;
use lgwks_std::process::{ProcessIdentity, identify_process};

use super::{ExecError, Ledger, abandon, program, spawn_failure};
use crate::executor::cgroup::{self, Admitted};
use crate::executor::rlimit::{CommandLimits, holds_space_and_time};
use crate::executor::system_tool::installed;

/// dash hands the command the environment it was given, on Linux and macOS alike.
const DASH: &str = "dash";

/// The shell that is the gate on a host without dash.
const SH: &str = "sh";

/// Reads the release word. End of file, a torn word or any other word runs nothing (exit 99).
const WAIT: &str = "IFS= read -r word && [ \"$word\" = go ] || exit 99; ";

/// Sets the six limit words of `CommandLimits::gate_words`. A limit the shell could not set runs
/// nothing (exit 98): `cap` accepts a refused `ulimit` only when the host's hard limit is already
/// at or under the value. Processes are set last, after the last fork.
const LIMITS: &str = "cap() { ulimit \"$1\" \"$2\" 2>/dev/null && return 0; \
    h=$(ulimit -H \"$1\" 2>/dev/null) && [ \"$h\" != unlimited ] && [ \"$h\" -le \"$2\" ]; }; \
    { [ \"$1\" = - ] || { ulimit -S -t \"$1\" && ulimit -H -t \"$2\"; } 2>/dev/null || cap -t \"$1\"; } && \
    cap -f \"$3\" && cap -n \"$4\" && { [ \"$5\" = - ] || cap -v \"$5\"; } && \
    { cap -u \"$6\" || cap -p \"$6\"; } || \
    { echo 'larry: a command limit could not be set' >&2; exit 98; }; \
    shift 6; ";

/// Becomes what was held. The names a stand-in shell would add to the environment are dropped.
const BECOME: &str = "unset PWD OLDPWD SHLVL h word; exec \"$@\"";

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
    let rest = if keeps_input { "" } else { NO_INPUT };
    let mut command = Command::new(gate_shell()?);
    command
        .args(["-c", &format!("{WAIT}{LIMITS}{BECOME}{rest}"), NAME])
        .args(limits.gate_words(holds_space_and_time()))
        .args(launch)
        .stdin(Stdio::piped());
    Ok(command)
}

/// The gate shell, dash else sh, as [`installed`].
fn gate_shell() -> io::Result<String> {
    installed(DASH).or_else(|| installed(SH)).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "no system dash or sh to gate the command",
        )
    })
}

/// `child`, one of the executor's own, held behind the gate in a process group of its own
/// (larry#1065). It gets the environment `child` names and nothing of the executor's, and no
/// stream. A program the host lacks is refused here, since the gate would answer with an exit code.
pub(super) fn held_child(child: &Command) -> io::Result<Command> {
    let named = |name: &str| child.get_envs().find(|entry| entry.0 == name);
    let path = named("PATH")
        .and_then(|(_, value)| value)
        .unwrap_or_default();
    let directory = child.get_current_dir();
    program::startable(
        &child.get_program().to_string_lossy(),
        None,
        directory.unwrap_or(Path::new(".")),
        &path.to_string_lossy(),
    )?;
    let mut command = Command::new(gate_shell()?);
    command
        .args(["-c", &format!("{WAIT}{BECOME}{NO_INPUT}"), NAME])
        .arg(child.get_program())
        .args(child.get_args())
        .env_clear()
        .envs(
            child
                .get_envs()
                .filter_map(|(name, value)| Some((name, value?))),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    Ok(command)
}

/// Lets the held `child` run and returns the gate's pipe, which closes when dropped.
pub(super) fn release(child: &mut Child) -> io::Result<ChildStdin> {
    let mut gate = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("the command has no start gate left"))?;
    gate.write_all(RELEASE)?;
    Ok(gate)
}

/// The identity of the held leader of `pgid`, which is killed with its group when it has none.
pub(super) fn identified(
    clock: &Clock,
    child: &mut Child,
    pgid: i32,
    program: &str,
) -> Result<ProcessIdentity, ExecError> {
    let refused = match identify_process(pgid) {
        Ok(Some(identity)) => return Ok(identity),
        Ok(None) => io::Error::other("the child vanished before it was identified"),
        Err(source) => source,
    };
    Err(abandon(clock, child, pgid, spawn_failure(program, refused)))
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
    let identity = identified(clock, child, pgid, program)?;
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
