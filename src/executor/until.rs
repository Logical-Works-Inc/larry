//! A child of the executor's own (git, for a clone) run in a process group of its own until it
//! exits or its caller says stop, so neither a huge repository nor a filter that hangs holds a
//! worker for good (larry#963, CWE-400).

use std::io;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, RecvTimeoutError};

use lgwks_runtime::kernel::clock::Clock;

use super::{CANCEL_POLL, abandon, await_group_gone, killed_status, settle_group, spawn_failure};
use crate::executor::ExecError;

/// Asked whether a child may go on; its first refusal ends the child.
pub(in crate::executor) type Stop<'a> = &'a dyn Fn() -> Result<(), ExecError>;

/// Runs `command`, whose streams the caller set, to its exit status, asking `stop` before
/// it starts and at most [`CANCEL_POLL`] apart while it runs. The first refusal kills the whole
/// group, confirms it gone, and is the answer; a status that arrived first wins.
///
/// # Errors
///
/// The refusal of `stop`, [`ExecError::Spawn`] naming `argv0`, and
/// [`ExecError::GroupSurvived`] for a group its kill did not end.
pub(in crate::executor) fn status_until(
    command: &mut Command,
    argv0: &str,
    stop: Stop<'_>,
) -> Result<ExitStatus, ExecError> {
    stop()?;
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    let (hand, handed) = mpsc::sync_channel::<Child>(1);
    let (sender, receiver) = mpsc::sync_channel::<io::Result<ExitStatus>>(1);
    // Started before the child, so a host with no thread left starts nothing. Not a scoped
    // thread: a child its kill did not end would hold the scope for good.
    std::thread::Builder::new()
        .name(String::from("larry-until"))
        .spawn(move || {
            if let Ok(mut child) = handed.recv() {
                // A caller that left has answered already, so nobody reads this status.
                drop(sender.send(child.wait()));
            }
        })
        .map_err(|source| spawn_failure(argv0, source))?;
    // Its own group, so a stop reaches a filter too. A terminal's Ctrl-C then does not: an
    // executor that dies here leaves the group running, and no ledger row names it.
    let mut child = command
        .process_group(0)
        .spawn()
        .map_err(|source| spawn_failure(argv0, source))?;
    let pgid = match i32::try_from(child.id()) {
        Ok(pid) => pid,
        Err(error) => {
            let refusal = spawn_failure(argv0, io::Error::other(error));
            return Err(super::discard(&mut child, refusal));
        }
    };
    if let Err(mpsc::SendError(mut child)) = hand.send(child) {
        let gone = spawn_failure(argv0, io::Error::other("the waiter ended before the child"));
        return Err(abandon(&clock, &mut child, pgid, gone));
    }
    await_status(&clock, &receiver, argv0, pgid, stop)
}

/// The child's status, or the refusal of `stop` once the group is confirmed gone.
fn await_status(
    clock: &Clock,
    receiver: &mpsc::Receiver<io::Result<ExitStatus>>,
    argv0: &str,
    pgid: i32,
    stop: Stop<'_>,
) -> Result<ExitStatus, ExecError> {
    loop {
        match receiver.recv_timeout(CANCEL_POLL) {
            Ok(status) => return status.map_err(|source| spawn_failure(argv0, source)),
            Err(RecvTimeoutError::Disconnected) => {
                let gone = io::Error::other("the waiter ended without a status");
                return Err(spawn_failure(argv0, gone));
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Err(refusal) = stop() {
                    let settled = settle_group(clock, pgid)
                        .and_then(|()| killed_status(clock, receiver, pgid).map(|_| ()))
                        .and_then(|()| await_group_gone(clock, pgid));
                    return match settled {
                        Ok(()) => Err(refusal),
                        Err(fault) => Err(ExecError::cleanup(
                            refusal,
                            "the group could not be settled",
                            fault,
                        )),
                    };
                }
            }
        }
    }
}

/// A child nothing stops, for the simulations of what is around it.
#[cfg(test)]
pub(in crate::executor) const UNBOUNDED: Stop<'static> = &|| Ok(());

#[cfg(test)]
#[path = "sim_until.rs"]
mod sim;
