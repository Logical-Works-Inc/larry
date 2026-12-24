//! Seeded simulations of a run cancelled at each step boundary (larry#506).
//!
//! Source: MCP 2025-11-25 (Cancellation: stop and free resources) and CWE-404
//! (improper resource release). One seed draws the commands and the boundary
//! the owner cancels at; the shipped executor runs the task through its gate.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use lgwks_std::json::json;
use lgwks_std::seeded::Seeded;

use super::Watch;
use crate::executor::sim_tree::{Scratch, Shape, origin, scratch, settings};
use crate::executor::{ExecError, Ledger, Settings, Task, execute_watched};
use crate::sim_error::SimError;

/// Seeds the sweep runs, each twice.
const SEEDS: u64 = 24;

/// Where the owner cancels a run of `commands` commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// Before the run is prepared.
    Start,
    /// At the clone, before git starts and before the first command.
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

/// A run that ended leaves no workspace under `state` and no process group in its ledger.
fn nothing_left(state: &std::path::Path, label: &str) -> Result<(), SimError> {
    let left = match std::fs::read_dir(state.join("ws")) {
        Ok(entries) => entries.count(),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => 0,
        Err(cause) => return Err(cause.into()),
    };
    assert_eq!(left, 0, "{label}: no workspace is left");
    assert!(
        Ledger::open(state)?.live_tasks()?.is_empty(),
        "{label}: no process group is left recorded"
    );
    Ok(())
}

/// A fresh state directory, an origin root with one git repository beneath it, and settings
/// that grant a run its reads and spawns.
fn host(label: &str, seed: u64) -> Result<(Scratch, Scratch, Settings, PathBuf), SimError> {
    let state = scratch(&format!("{label}-state"))?;
    let root = scratch(&format!("{label}-origin"))?;
    let settings = settings(&state, Some("file.read,process.spawn"))?;
    let repository = origin(&settings, &root, seed, Shape::Git)?.dir;
    Ok((state, root, settings, repository))
}

/// Whether a command of a run under `state` has written `started` into its tree: the run's own,
/// or the one nested for the "before" measure. A confined command writes nowhere else
/// (larry#498), and the run removes its trees when it ends.
fn marked(state: &Path) -> bool {
    let absent = |cause: std::io::Error| {
        assert_eq!(cause.kind(), std::io::ErrorKind::NotFound, "{cause}");
        false
    };
    match std::fs::read_dir(state.join("ws")) {
        Ok(mut runs) => runs.any(|run| match run {
            Ok(run) => {
                run.path().join("tree/started").exists()
                    || run.path().join("before/tree/started").exists()
            }
            Err(cause) => absent(cause),
        }),
        Err(cause) => absent(cause),
    }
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
    let (state, _root, settings, repository) = host("watch", seed)?;
    let document = json!({
        "repo": repository.to_string_lossy(),
        "base": "HEAD",
        "acceptance": vec![vec!["true"]; commands]
    });
    let task = Task::parse(document.to_string().as_bytes()).map_err(ExecError::Task)?;
    let heard = Cell::new(0_usize);
    let asked = Cell::new(0_usize);
    // The owner is asked once as the run starts and once before git starts; from
    // there the count of finished commands decides.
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
    nothing_left(&state, &format!("seed {seed} {at:?}"))?;
    Ok(Ran {
        commands,
        at,
        heard: heard.get(),
        sealed,
    })
}

/// The proof command the owner cancels in.
#[derive(Debug, Clone, Copy)]
enum Proof {
    /// A number measured before the change.
    Before,
    /// A journey, cancelled while it runs.
    Journey,
    /// The mutation run.
    Mutation,
    /// A journey, cancelled once the last acceptance command finished and before it starts.
    Unstarted,
}

/// A cancel while a proof command runs, or between the last acceptance command and the first
/// proof command, kills it, seals nothing and leaves no workspace and no process group
/// (larry#701, larry#506).
#[test]
fn sim_a_cancel_at_a_proof_command_seals_nothing_and_leaves_nothing() -> Result<(), SimError> {
    for (seed, at) in (0_u64..).zip([
        Proof::Before,
        Proof::Journey,
        Proof::Mutation,
        Proof::Unstarted,
    ]) {
        let (state, _root, settings, repository) = host("watch-proof", seed)?;
        // The command says it started, then waits far past the cancel.
        let held = json!(["sh", "-c", ": > started && exec sleep 60"]);
        let seen = Cell::new(false);
        let started = || {
            seen.set(seen.get() || marked(&state));
            seen.get()
        };
        let proof = match at {
            Proof::Before => {
                json!({"numbers": [{"claim": "speed", "name": "n", "command": held}]})
            }
            Proof::Journey | Proof::Unstarted => json!({"journeys": [held]}),
            Proof::Mutation => json!({"mutants": {"command": held, "outcomes": "out.json"}}),
        };
        let document = json!({
            "repo": repository.to_string_lossy(),
            "base": "HEAD",
            "acceptance": [["true"]],
            "timeout_ms": 20_000,
            "proof": proof,
        });
        let task = Task::parse(document.to_string().as_bytes()).map_err(ExecError::Task)?;
        let finished = Cell::new(false);
        let cancelled = || {
            let marked = started();
            match at {
                Proof::Unstarted => finished.get(),
                Proof::Before | Proof::Journey | Proof::Mutation => marked,
            }
        };
        let ran = |_finished: usize, _total: usize| finished.set(true);
        let outcome = execute_watched(
            &task,
            &settings,
            Watch {
                cancelled: &cancelled,
                ran: &ran,
            },
        );
        assert!(
            matches!(outcome, Err(ExecError::Cancelled)),
            "{at:?}: a cancelled run seals nothing: {outcome:?}"
        );
        assert_eq!(
            seen.get(),
            !matches!(at, Proof::Unstarted),
            "{at:?}: nothing starts after the cancel"
        );
        nothing_left(&state, &format!("{at:?}"))?;
    }
    Ok(())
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
