//! Seeded simulations of the command path on Windows (larry#962), run on every host. Requirement:
//! whatever is asked, wherever and by whom, the answer is one typed refusal that names the program
//! and the directory, and neither a program nor its owner's callback starts.

use std::cell::Cell;
use std::io;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
use std::time::Duration;

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::seeded::Seeded;

use super::await_gone;
#[cfg(unix)]
use super::{RunHooks, run_command, status_until, with_server};
#[cfg(unix)]
use crate::executor::command::{Owner, Place};
#[cfg(unix)]
use crate::executor::confine::{Confine, Platform, Reach};
#[cfg(unix)]
use crate::executor::rlimit::CommandLimits;
#[cfg(unix)]
use crate::executor::sim_tree::{path_env, scratch};
#[cfg(unix)]
use crate::executor::{ExecError, Ledger};
use crate::sim_error::SimError;

/// Seeds each simulation draws.
const SEEDS: u64 = 32;

/// The program and the directory a refusal names; anything else is not the refusal.
#[cfg(unix)]
fn named<T>(outcome: Result<T, ExecError>) -> Result<(String, PathBuf), SimError> {
    match outcome {
        Err(ExecError::NotStarted {
            program,
            directory,
            platform: "windows",
        }) => Ok((program, directory)),
        Err(cause) => Err(SimError::Exec(cause)),
        Ok(_) => Err(SimError::Missing("a refusal: a program started")),
    }
}

/// A command, the executor's own git and an added server are each refused before anything of
/// theirs exists: the program each names would leave a file, and none does.
#[cfg(unix)]
#[test]
fn sim_windows_starts_nothing() -> Result<(), SimError> {
    let state = scratch("run-windows")?;
    let ledger = Ledger::open(&state)?;
    let clock = Clock::virtual_at(Duration::from_secs(1));
    let path = path_env()?;
    let limits = CommandLimits::SHIPPED;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let home = state.join(format!("d{}", rng.below(4)?));
        std::fs::create_dir_all(&home)?;
        let mark = home.join("ran");
        let argv = vec![
            String::from("touch"),
            mark.display().to_string(),
            format!("{}", rng.below(u64::MAX)?),
        ];
        let asked = Cell::new(false);
        let cancelled = || {
            asked.set(true);
            false
        };
        let place = if rng.below(2)? == 0 {
            Place::Open(&home)
        } else {
            Place::Server(&home)
        };
        let hooks = RunHooks::new(&cancelled, None, limits, "tenant");
        let wait = Duration::from_secs(5);
        let refused = run_command(&argv, place, &path, wait, &ledger, "task", hooks);
        assert_eq!(
            named(refused)?,
            (String::from("touch"), home.clone()),
            "seed {seed}"
        );
        let owner = Owner {
            state: &state,
            task_id: "run",
        };
        let stop = || {
            asked.set(true);
            Ok(())
        };
        let mut command = Command::new("touch");
        command.arg(&mark);
        assert_eq!(
            named(status_until(&command, "git", owner, &stop))?,
            (String::from("git"), state.join("ws").join("run")),
            "seed {seed}: the clone's own directory"
        );
        let heard = Cell::new(false);
        let served = with_server(
            &argv,
            (&home, &path),
            (&clock, &ledger, "tenant", "task", limits),
            |_input, _output| heard.set(true),
        );
        assert_eq!(
            named(served)?,
            (String::from("touch"), home.clone()),
            "seed {seed}"
        );
        assert!(
            !mark.exists() && !asked.get() && !heard.get(),
            "seed {seed}: nothing started and nobody was asked"
        );
    }
    assert!(ledger.live_tasks()?.is_empty(), "no group was recorded");
    Ok(())
}

/// A command confined to a copy is refused by the copy it was for, and a command of no words has
/// no program to name.
#[cfg(unix)]
#[test]
fn a_confined_command_is_refused_by_its_own_copy() -> Result<(), SimError> {
    let state = scratch("run-windows-copy")?;
    let ledger = Ledger::open(&state)?;
    let copy = state.join("ws").join("task");
    let (tree, tmp) = (copy.join("tree"), copy.join("tmp"));
    std::fs::create_dir_all(&tree)?;
    std::fs::create_dir_all(&tmp)?;
    let path = path_env()?;
    let reach = Reach {
        path_env: &path,
        home: None,
        network: false,
        key: None,
    };
    let confine =
        Confine::new(Platform::host(), &state, &tree, &tmp, reach).map_err(ExecError::Confine)?;
    let hooks = RunHooks::new(&|| false, None, CommandLimits::SHIPPED, "tenant");
    let wait = Duration::from_secs(5);
    let refused = run_command(
        &[],
        Place::Confined(&confine),
        &path,
        wait,
        &ledger,
        "t",
        hooks,
    );
    assert_eq!(
        named(refused)?,
        (String::new(), confine.tree().to_path_buf())
    );
    Ok(())
}

/// The reap's probe is asked once and believed: a group still there keeps its record, and a probe
/// that cannot answer is the error.
#[test]
fn sim_windows_asks_after_a_group_once() -> Result<(), SimError> {
    let clock = Clock::virtual_at(Duration::from_secs(1));
    for seed in 0..SEEDS {
        let there = Seeded::from_seed(seed).below(2)? == 0;
        let asks = Cell::new(0_u32);
        let gone = await_gone(&clock, || {
            asks.set(asks.get().saturating_add(1));
            Ok::<bool, io::Error>(there)
        })?;
        assert_eq!((gone, asks.get()), (!there, 1), "seed {seed}");
    }
    let refused = await_gone(&clock, || Err::<bool, _>(io::Error::other("no answer")));
    assert!(refused.is_err(), "a probe that fails settles nothing");
    Ok(())
}
