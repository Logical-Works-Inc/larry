//! A child of the executor's own (git, for a clone) run in a process group of its own until it
//! exits or its caller says stop, so neither a huge repository nor a filter that hangs holds a
//! worker for good (larry#963, CWE-400). It is held until its group is on record, so the next
//! start can end it when the executor dies beside it (larry#1065).

use std::io;
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, RecvTimeoutError};

use lgwks_runtime::kernel::clock::Clock;

use super::hold::{held_child, identified, release};
use super::{CANCEL_POLL, abandon, await_group_gone, killed_status, settle_group, spawn_failure};
use crate::executor::ExecError;
use crate::executor::clones::{Owner, Record};

/// Asked whether a child may go on; its first refusal ends the child.
pub(in crate::executor) type Stop<'a> = &'a dyn Fn() -> Result<(), ExecError>;

/// Runs `command`, with the environment it names alone and no stream, to its exit status, asking
/// `stop` before it starts and at most [`CANCEL_POLL`] apart while it runs. The first refusal
/// kills it and is the answer; a status that arrived first wins. Either way the group's record
/// under `owner` goes once the whole group is confirmed gone; a group that is not keeps it.
///
/// # Errors
///
/// The refusal of `stop`, [`ExecError::Spawn`] naming `argv0`, [`ExecError::GroupSurvived`] for a
/// group its kill did not end, and [`ExecError::Reap`] for a record that cannot be written, with
/// nothing run.
pub(in crate::executor) fn status_until(
    command: &Command,
    argv0: &str,
    owner: Owner<'_>,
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
    let mut child = held_child(command)
        .and_then(|mut held| held.spawn())
        .map_err(|source| spawn_failure(argv0, source))?;
    let pgid = match i32::try_from(child.id()) {
        Ok(pid) => pid,
        Err(error) => {
            let refusal = spawn_failure(argv0, io::Error::other(error));
            return Err(super::discard(&mut child, refusal));
        }
    };
    let record = recorded(&clock, &mut child, pgid, argv0, owner)?;
    if let Err(mpsc::SendError(mut child)) = hand.send(child) {
        let gone = spawn_failure(argv0, io::Error::other("the waiter ended before the child"));
        return Err(abandon(&clock, &mut child, pgid, gone));
    }
    let ended = await_status(&clock, &receiver, argv0, pgid, stop);
    // A member that outlived git, whatever ended it, goes too: the record names its leader alone.
    let settled = settle_group(&clock, pgid)
        .and_then(|()| await_group_gone(&clock, pgid))
        .and_then(|()| record.remove());
    match (ended, settled) {
        (ended, Ok(())) => ended,
        (Ok(_), Err(fault)) => Err(fault),
        (Err(refusal), Err(fault)) => Err(ExecError::cleanup(
            refusal,
            "the group could not be settled",
            fault,
        )),
    }
}

/// Records the held leader of `pgid` under `owner` and only then lets it run. One that cannot be
/// identified, recorded or released is killed, so what it was held to run never runs; the record
/// of one that could not be released names a dead group, which the next start drops.
fn recorded(
    clock: &Clock,
    child: &mut Child,
    pgid: i32,
    argv0: &str,
    owner: Owner<'_>,
) -> Result<Record, ExecError> {
    let leader = identified(clock, child, pgid, argv0)?;
    let record = match owner.record(&leader) {
        Ok(record) => record,
        Err(error) => return Err(abandon(clock, child, pgid, error)),
    };
    match release(child) {
        Ok(_gate) => Ok(record),
        Err(source) => Err(abandon(clock, child, pgid, spawn_failure(argv0, source))),
    }
}

/// The child's status, or the refusal of `stop` once the child is dead.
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
                    let killed = settle_group(clock, pgid)
                        .and_then(|()| killed_status(clock, receiver, pgid));
                    return match killed {
                        Ok(_status) => Err(refusal),
                        Err(fault) => Err(ExecError::cleanup(
                            refusal,
                            "the leader could not be killed",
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
