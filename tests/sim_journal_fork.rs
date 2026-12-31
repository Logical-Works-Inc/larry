//! A journal reopened while another thread of the process starts commands (larry#1057).
//!
//! The store's lock is a `flock`: it belongs to the open file description, and a forked child
//! holds a copy of that until it execs (flock(2), fork(2)). The store unlocks as it closes, which
//! lets the child's copy go too, so a closed journal opens at once. A writer that is really there,
//! in this process or another, is still refused typed.

use crate::sim_kit;
use crate::support;

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::Journal;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::restore;
use lgwks_runtime::kernel::journal::JournalError;
use lgwks_std::seeded::Seeded;

use sim_kit::{JOURNAL_KEY, Offer, Sim, fresh_journal, read_work};
use support::{TestRuntime, clock, settings};

/// Threads that start commands beside the one that reopens.
const SPAWNERS: usize = 3;

/// The `FileRead` runtime over the durable file at `path`.
pub(crate) fn durable(path: &Path) -> Sim<TestRuntime> {
    let settings = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    let journal = Journal::open(path, settings.journal_capacity, &JOURNAL_KEY)?;
    Ok(restore(settings, ScriptedOwner::new(), clock()?, journal)?)
}

/// Raised when it drops, so the spawning threads end however the work beside them does.
struct Raise<'a>(&'a AtomicBool);

impl Drop for Raise<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// `work` run while [`SPAWNERS`] threads each start one command after another.
pub(crate) fn beside_spawns<T>(work: impl FnOnce() -> Sim<T>) -> Sim<T> {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let spawners: Vec<_> = (0..SPAWNERS)
            .map(|_| {
                scope.spawn(|| -> std::io::Result<()> {
                    while !done.load(Ordering::Acquire) {
                        Command::new("true").status()?;
                    }
                    Ok(())
                })
            })
            .collect();
        let raise = Raise(&done);
        let answer = work();
        drop(raise);
        for spawner in spawners {
            spawner
                .join()
                .map_err(|cause| format!("a spawning thread panicked: {cause:?}"))??;
        }
        answer
    })
}

/// Whether `opened` is the typed refusal a second writer gets.
pub(crate) fn is_locked(opened: &Result<Journal, RuntimeError>) -> bool {
    matches!(
        *opened,
        Err(RuntimeError::Durable(JournalError::Locked { .. }))
    )
}

/// Another process that holds the lock on the file at `path`: `cat` waits for input that never
/// comes with the locked description as its output. Nothing here keeps that description.
fn other_writer(path: &Path) -> Sim<Child> {
    let file = std::fs::OpenOptions::new().append(true).open(path)?;
    file.lock()?;
    Ok(Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(file)
        .spawn()?)
}

/// A runtime closed and restored over its file again and again, a seeded amount of work between,
/// while other threads start commands: every reopen is let in and holds what was acknowledged.
#[test]
fn sim_a_journal_reopens_while_other_threads_start_commands() -> Sim<()> {
    beside_spawns(|| {
        for seed in 0_u64..8 {
            let mut draw = Seeded::from_seed(seed);
            let (_guard, path) = fresh_journal("fork", seed)?;
            let mut held = 0_usize;
            for round in 1_u8..=100 {
                let mut runtime = durable(&path)
                    .map_err(|refusal| format!("seed {seed} reopen {round}: {refusal}"))?;
                assert_eq!(runtime.journal().len(), held, "seed {seed} reopen {round}");
                if draw.below(8)? == 0 {
                    let work = read_work(round, 1, ReconciliationStrategy::Queryable);
                    runtime.offer(round, &work)?;
                    runtime.tick()?;
                }
                held = runtime.journal().len();
            }
            assert!(held > 0, "seed {seed}: some round worked");
        }
        Ok(())
    })
}

/// A live handle of this process and a live writer in another are each refused typed while
/// commands start, also when this process closed the file a moment before the writer took it,
/// and the file is let in, whole, once the writer and the commands are gone.
#[test]
fn sim_a_real_second_writer_is_refused_while_other_threads_start_commands() -> Sim<()> {
    let left = beside_spawns(|| {
        let mut left = Vec::new();
        for seed in 0_u64..2 {
            let mut draw = Seeded::from_seed(seed);
            let (guard, path) = fresh_journal("fork-writer", seed)?;
            let mut first = durable(&path)?;
            for run in 1..=u8::try_from(draw.below(3)?)?.saturating_add(1) {
                let second = Journal::open(&path, 4096, &JOURNAL_KEY);
                assert!(is_locked(&second), "seed {seed} run {run}: {second:?}");
                let work = read_work(run, 1, ReconciliationStrategy::Queryable);
                first.offer(run, &work)?;
                first.tick()?;
            }
            let held = first.journal().len();
            drop(first);

            let mut writer = other_writer(&path)?;
            let refused = Journal::open(&path, 4096, &JOURNAL_KEY);
            writer.kill()?;
            writer.wait()?;
            assert!(is_locked(&refused), "seed {seed}: {refused:?}");
            left.push((guard, path, held));
        }
        Ok(left)
    })?;
    for (_guard, path, held) in left {
        assert_eq!(
            Journal::open(&path, 4096, &JOURNAL_KEY)?.len(),
            held,
            "the refusals cost the file nothing"
        );
    }
    Ok(())
}
