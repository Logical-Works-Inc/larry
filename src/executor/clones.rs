//! The process groups of the clones in progress (larry#1065): one empty file under
//! `<state>/clones` for each, named by its run, its leader's pid and that pid's start, written
//! while git is held and removed once its group is gone, so the next start ends a clone whose
//! executor died.
//!
//! Files, not a table of `executor.db`: every row of `live_groups` is a command, and a removal
//! must not wait on the store's one writer between a clone and the run's first command.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::process::{OrphanReap, ProcessIdentity, process_group_exists, reap_orphaned_group};

use super::run::await_gone;
use super::{ExecError, private_tree};

/// The directory under the state directory that holds the records.
const CLONES_DIR: &str = "clones";

/// Between the parts of a record's name: in no run id, no pid and no start token.
const SEPARATOR: char = '@';

/// The run a clone is made for.
#[derive(Clone, Copy)]
pub(super) struct Owner<'a> {
    /// The state directory.
    pub(super) state: &'a Path,
    /// The run's id, whose lock says whether the clone may be ended.
    pub(super) task_id: &'a str,
}

impl Owner<'_> {
    /// Records the group `leader` leads. One empty file made at once is never read torn, and its
    /// name is no other clone's, so removing it never removes a later run's.
    pub(super) fn record(self, leader: &ProcessIdentity) -> Result<Record, ExecError> {
        let directory = private_tree(self.state, &[CLONES_DIR]).map_err(ExecError::Reap)?;
        let path = directory.join(format!(
            "{}{SEPARATOR}{}{SEPARATOR}{}",
            self.task_id,
            leader.pid(),
            leader.started()
        ));
        File::create_new(&path).map_err(ExecError::Reap)?;
        Ok(Record { path })
    }
}

/// One recorded group.
pub(super) struct Record {
    /// The record's file.
    path: PathBuf,
}

impl Record {
    /// Drops the record of a group that is gone.
    pub(super) fn remove(self) -> Result<(), ExecError> {
        forget(&self.path)
    }
}

/// Removes the record at `path`; one another start removed first is gone all the same.
fn forget(path: &Path) -> Result<(), ExecError> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(ExecError::Reap(error)),
        _ => Ok(()),
    }
}

/// The run and the leader a record's name holds, or `None` when it was not written here.
fn parse(name: &str) -> Option<(&str, ProcessIdentity)> {
    let mut parts = name.splitn(3, SEPARATOR);
    let (task_id, pid, started) = (parts.next()?, parts.next()?, parts.next()?);
    let leader = ProcessIdentity::new(pid.parse().ok()?, started).ok()?;
    Some((task_id, leader))
}

/// Ends every recorded clone whose run `held` says no executor holds any more. A name that holds
/// no identity is dropped unsignalled, and a group that outlives its kill keeps its record for the
/// next start, both as `Ledger::reap` does for a command's row.
///
/// The record is read before the lock is asked: a run writes one only under its lock, so a record
/// read here whose lock is then free is a dead run's, never a live retry's under the same id.
pub(super) fn reap(
    clock: &Clock,
    state: &Path,
    held: impl Fn(&str) -> bool,
) -> Result<(), ExecError> {
    let entries = match std::fs::read_dir(state.join(CLONES_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(ExecError::Reap(error)),
    };
    for entry in entries {
        let entry = entry.map_err(ExecError::Reap)?;
        if entry.file_type().map_err(ExecError::Reap)?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let ended = match name.to_str().and_then(parse) {
            Some((task_id, _)) if held(task_id) => false,
            Some((_, leader)) => ended(clock, &leader)?,
            None => true,
        };
        if ended {
            forget(&entry.path())?;
        }
    }
    Ok(())
}

/// Ends the group `leader` led and says whether it is gone. A pid the system gave to another
/// process proves it: no number is reissued while a group still carries it. With the leader gone
/// nothing was signalled, so there is nothing to wait for.
fn ended(clock: &Clock, leader: &ProcessIdentity) -> Result<bool, ExecError> {
    let there = || process_group_exists(leader.pid()).map_err(ExecError::Reap);
    match reap_orphaned_group(leader).map_err(ExecError::Reap)? {
        OrphanReap::LeaderReused { .. } => Ok(true),
        OrphanReap::LeaderGone => there().map(|exists| !exists),
        OrphanReap::Signalled { .. } | _ => await_gone(clock, there),
    }
}

/// Seeded simulations of the records and their reap.
#[cfg(test)]
#[path = "sim_clones.rs"]
mod sim;
