//! Seeded simulations of the clones on record (larry#1065): the next start ends a dead run's
//! clone, leaves a live run's alone and signals nothing it cannot name.
//!
//! Source: CWE-404 (improper resource release) and kill(2), whose target is a number the system
//! hands on, so a record names the process by its start too. The processes are real.

use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::thread::JoinHandle;

use lgwks_std::process::{
    ProcessIdentity, identify_process, kill_process_group, process_group_exists,
};
use lgwks_std::seeded::Seeded;

use super::{CLONES_DIR, Owner, parse, reap};
use crate::executor::sim_tree::scratch;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Pieces a record's name is built from: whole parts, torn ones and what another program writes.
const PIECES: [&str; 8] = [
    "run",
    "0",
    "-1",
    "1",
    "99999999999",
    "proc:x:1",
    "kinfo:1.000000",
    ".swp",
];

/// A process leading its own group, ended when dropped so a failed simulation leaves none.
struct Leader {
    /// Its pid and start.
    identity: ProcessIdentity,
    /// The thread that reaps it, as init reaps a dead executor's child.
    waiter: Option<JoinHandle<std::io::Result<ExitStatus>>>,
}

impl Leader {
    /// Starts `script` in a group of its own.
    fn start(script: &str) -> Result<Leader, Box<dyn std::error::Error>> {
        let mut child = Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .spawn()?;
        let identity = identify_process(i32::try_from(child.id())?)?.ok_or("a live leader")?;
        let waiter = std::thread::Builder::new().spawn(move || child.wait())?;
        Ok(Leader {
            identity,
            waiter: Some(waiter),
        })
    }

    /// Whether anything of its group is left.
    fn there(&self) -> std::io::Result<bool> {
        process_group_exists(self.identity.pid())
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        // A group already gone is what was wanted, and its leader has a status either way.
        let killed = kill_process_group(self.identity.pid());
        if let Some(waiter) = self.waiter.take() {
            let ended = waiter.join();
            assert!(
                std::thread::panicking() || matches!(ended, Ok(Ok(_))),
                "the leader was not reaped: {ended:?}, the kill: {killed:?}"
            );
        }
    }
}

/// The names on record under `state`, sorted.
fn names(state: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(state.join(CLONES_DIR))? {
        found.push(entry?.file_name().to_string_lossy().into_owned());
    }
    found.sort();
    Ok(found)
}

/// Runs of one state directory die and live in every mix: a start ends exactly the dead ones'
/// clones, and a live one's keeps running and stays on record.
#[test]
fn sim_a_start_ends_a_dead_runs_clone_and_never_a_live_ones() -> TestResult {
    let clock = crate::runtime::live_clock()?;
    for seed in [1_u64, 7, 0x1065, 0xDEAD_BEEF] {
        let mut rng = Seeded::from_seed(seed);
        let state = scratch("clones-mix")?;
        let mut runs = Vec::new();
        for at in 0..4_u32 {
            let leader = Leader::start("exec sleep 300")?;
            let task = format!("run-{at}");
            let owner = Owner {
                state: &state,
                task_id: &task,
            };
            let _kept = owner.record(&leader.identity)?;
            // The first is always dead and the second always live.
            let live = at == 1 || (at > 1 && rng.below(2)? == 0);
            runs.push((task, live, leader));
        }
        reap(&clock, &state, |task| {
            runs.iter().any(|&(ref run, live, _)| run == task && live)
        })?;
        for &(ref task, live, ref leader) in &runs {
            assert_eq!(leader.there()?, live, "seed {seed:#x}: {task}");
        }
        let kept: Vec<String> = names(&state)?;
        let live = runs.iter().filter(|&&(_, live, _)| live);
        assert_eq!(kept.len(), live.clone().count(), "seed {seed:#x}");
        for run in live {
            let on_record = kept
                .iter()
                .filter_map(|name| parse(name))
                .any(|(task, identity)| task == run.0 && identity == run.2.identity);
            assert!(on_record, "seed {seed:#x}: {} lost its record", run.0);
        }
    }
    Ok(())
}

/// A pid the system gave to another process is dropped with nothing signalled. A group whose
/// leader is gone cannot be told from a later one under the number, so it is left alone and on
/// record until it is gone.
#[test]
fn sim_a_group_the_record_cannot_name_is_never_signalled() -> TestResult {
    let clock = crate::runtime::live_clock()?;
    let state = scratch("clones-named")?;
    let owner = Owner {
        state: &state,
        task_id: "run",
    };
    let stranger = Leader::start("exec sleep 300")?;
    let started = format!("{}9", stranger.identity.started());
    let _reused = owner.record(&ProcessIdentity::new(stranger.identity.pid(), &started)?)?;
    reap(&clock, &state, |_| false)?;
    assert!(stranger.there()?, "a stranger was signalled");
    assert!(names(&state)?.is_empty(), "a reused pid stays on record");

    let mut orphaned = Leader::start("sleep 300 & exit 0")?;
    let waiter = orphaned.waiter.take().ok_or("a waiter")?;
    let ended = waiter
        .join()
        .map_err(|panic| format!("the waiter panicked: {panic:?}"))??;
    assert!(ended.success(), "the leader ends by itself: {ended}");
    let _kept = owner.record(&orphaned.identity)?;
    reap(&clock, &state, |_| false)?;
    assert!(orphaned.there()?, "a group with no leader was signalled");
    assert_eq!(
        names(&state)?.len(),
        1,
        "a group still there lost its record"
    );
    Ok(())
}

/// Whatever stands among the records, a start neither fails nor signals for it: a name that holds
/// no identity is dropped, one that does reads back as what was written.
#[test]
fn sim_a_hostile_name_is_dropped_and_never_refuses_the_start() -> TestResult {
    let clock = crate::runtime::live_clock()?;
    let state = scratch("clones-hostile")?;
    reap(&clock, &state, |_| false)?;
    let directory = state.join(CLONES_DIR);
    std::fs::create_dir_all(directory.join("a-directory"))?;
    let mut whole = 0_u32;
    for seed in 0..512_u64 {
        let mut rng = Seeded::from_seed(seed);
        let mut name = String::from("n");
        for _ in 0..rng.index(5)? {
            name.push_str(["", "@"].get(rng.index(2)?).ok_or("a joint")?);
            name.push_str(PIECES.get(rng.index(PIECES.len())?).ok_or("a piece")?);
        }
        if let Some((task, leader)) = parse(&name) {
            whole = whole.saturating_add(1);
            assert!(leader.pid() > 0, "seed {seed}: {name}");
            let back = format!("{task}@{}@{}", leader.pid(), leader.started());
            assert_eq!(parse(&back), Some((task, leader)), "seed {seed}: {name}");
            continue;
        }
        std::fs::write(directory.join(&name), b"")?;
    }
    assert!(whole > 0, "no seed built a whole name");
    reap(&clock, &state, |_| false)?;
    assert_eq!(names(&state)?, ["a-directory"], "only files are records");
    Ok(())
}
