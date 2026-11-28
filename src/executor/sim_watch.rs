//! Seeded simulations of a run cancelled at each step boundary (larry#506).
//!
//! Source: MCP 2025-11-25 (Cancellation: stop and free resources) and CWE-404
//! (improper resource release). One seed draws the commands and the boundary
//! the owner cancels at; the shipped executor runs the task through its gate.

use std::cell::Cell;

use lgwks_std::json::json;
use lgwks_std::seeded::Seeded;

use super::Watch;
use crate::executor::sim_tree::{Origin, Shape, origin, scratch, settings};
use crate::executor::{ExecError, Ledger, Task, execute_watched};
use crate::sim_error::SimError;

/// Seeds the sweep runs, each twice.
const SEEDS: u64 = 24;

/// Where the owner cancels a run of `commands` commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// Before the run is prepared.
    Start,
    /// After the clone, before the first command.
    Cloned,
    /// Once this many commands have finished.
    Ran(usize),
    /// Never.
    Never,
}

/// What one run did: its commands, where it was cancelled, how many the owner
/// heard finish, and whether it sealed.
#[derive(Debug, PartialEq, Eq)]
struct Ran {
    /// Commands the task names.
    commands: usize,
    /// The drawn boundary.
    at: At,
    /// Finished commands reported to the owner.
    heard: usize,
    /// Whether a report was sealed.
    sealed: bool,
}

/// One run under seed `seed`, with what it left behind checked.
fn replay(seed: u64) -> Result<Ran, SimError> {
    let mut stream = Seeded::from_seed(seed);
    let commands = usize::try_from(stream.below(3)?)?.saturating_add(1);
    let after = usize::try_from(stream.below(u64::try_from(commands)?)?)?.saturating_add(1);
    let at = match seed.checked_rem(4) {
        Some(0) => At::Start,
        Some(1) => At::Cloned,
        Some(2) => At::Ran(after),
        _ => At::Never,
    };
    let state = scratch("watch-state")?;
    let root = scratch("watch-origin")?;
    let settings = settings(&state, Some("file.read,process.spawn"))?;
    let Origin {
        dir: repository, ..
    } = origin(&settings, &root, seed, Shape::Git)?;
    let document = json!({
        "repo": repository.to_string_lossy(),
        "base": "HEAD",
        "acceptance": vec![vec!["true"]; commands]
    });
    let task = Task::parse(document.to_string().as_bytes()).map_err(ExecError::Task)?;
    let heard = Cell::new(0_usize);
    let asked = Cell::new(0_usize);
    // The owner is asked once as the run starts and once after the clone, before
    // any command; from there the count of finished commands decides.
    let cancelled = || {
        asked.set(asked.get().saturating_add(1));
        match at {
            At::Start => true,
            At::Cloned => asked.get() >= 2,
            At::Ran(finished) => heard.get() >= finished,
            At::Never => false,
        }
    };
    let ran = |finished: usize, total: usize| {
        assert_eq!(total, commands, "seed {seed}: every command is counted");
        assert_eq!(
            finished,
            heard.get().saturating_add(1),
            "seed {seed}: progress only increases, one command at a time"
        );
        heard.set(finished);
    };
    let outcome = execute_watched(
        &task,
        &settings,
        Watch {
            cancelled: &cancelled,
            ran: &ran,
        },
    );
    let sealed = match outcome {
        Ok(report) => {
            assert!(report.accepted(), "seed {seed}: a sealed run is whole");
            true
        }
        Err(ExecError::Cancelled) => false,
        Err(other) => return Err(other.into()),
    };
    let left = match std::fs::read_dir(state.join("ws")) {
        Ok(entries) => entries.count(),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => 0,
        Err(cause) => return Err(cause.into()),
    };
    assert_eq!(left, 0, "seed {seed} {at:?}: no workspace is left");
    assert!(
        Ledger::open(&state)?.live_tasks()?.is_empty(),
        "seed {seed} {at:?}: no process group is left recorded"
    );
    Ok(Ran {
        commands,
        at,
        heard: heard.get(),
        sealed,
    })
}

/// A cancel at any boundary stops the run there with nothing sealed and nothing
/// left; one that arrives after the last command changes nothing; and one seed
/// replays to one outcome.
#[test]
fn sim_a_cancel_at_any_boundary_seals_nothing_and_leaves_nothing() -> Result<(), SimError> {
    for seed in 0..SEEDS {
        let first = replay(seed)?;
        let second = replay(seed)?;
        assert_eq!(first, second, "seed {seed}: one seed, one outcome");
        let (heard, sealed) = match first.at {
            At::Start | At::Cloned => (0, false),
            At::Ran(finished) => (finished, finished == first.commands),
            At::Never => (first.commands, true),
        };
        assert_eq!(
            (first.heard, first.sealed),
            (heard, sealed),
            "seed {seed} {:?} of {} commands",
            first.at,
            first.commands
        );
    }
    Ok(())
}
