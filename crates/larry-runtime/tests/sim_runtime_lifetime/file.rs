//! larry#792: a journal file retires finished runs and is rewritten, so a durable
//! runtime outlives its run table and its byte quota, and a crash at any point of
//! the rewrite leaves one authoritative file.

use std::path::{Path, PathBuf};

use super::*;

/// The tenant of the `index`th run under `seed`.
fn holder(seed: u64, index: u64) -> TenantId {
    tenant(drawn(seed, index))
}

/// Sixteen tenants, a table of `runs` runs and a journal of `quota` bytes.
fn bounded(runs: usize, quota: usize) -> Sim<RuntimeSettings> {
    let mut bounded = holding(runs)?;
    bounded.max_tenants = 16;
    bounded.journal_bytes = quota;
    Ok(bounded)
}

/// The runtime restored from the journal file at `path`.
fn over(path: &Path, settings: RuntimeSettings, owner: ScriptedOwner) -> Sim<TestRuntime> {
    let journal = Journal::open(path, settings.journal_capacity, &JOURNAL_KEY)?;
    Ok(restore(settings, owner, clock()?, journal)?)
}

/// Where the rewrite of the journal at `path` is made before it takes its place.
fn rewrite_of(path: &Path) -> PathBuf {
    let mut next = path.as_os_str().to_os_string();
    next.push(".next");
    PathBuf::from(next)
}

/// Every sealed answer and refusal of the retired `index`th run.
fn answers(runtime: &mut TestRuntime, seed: u64, index: u64) -> Sim {
    let owner = holder(seed, index);
    let projection = runtime.projection();
    assert_eq!(
        projection.run_state(run_of(index)),
        Some(RunState::Completed),
        "seed {seed}: run {index}"
    );
    assert_eq!(
        projection.run_tenant(run_of(index)),
        Some(owner),
        "run {index}"
    );
    let replay = runtime.submit(command(owner, index)?);
    assert!(
        matches!(replay, Err(RuntimeError::RunRetired { .. })),
        "seed {seed}: {replay:?}"
    );
    let stranger = tenant(drawn(seed, index).rem_euclid(16).saturating_add(1));
    let spare = index.saturating_add(1_000_000);
    let trespass = runtime.submit(work(stranger, spare, index, spare)?);
    assert!(
        matches!(trespass, Err(RuntimeError::RunTenantMismatch { .. })),
        "seed {seed}: {trespass:?}"
    );
    Ok(())
}

/// What each of the sixteen tenants still has to spend.
fn budgets(runtime: &TestRuntime) -> Vec<u64> {
    (1..=16_u8)
        .map(|byte| runtime.remaining_budget(tenant(byte)))
        .collect()
}

/// A durable runtime runs far more work than its table and its byte quota hold,
/// the file stays small, and a restart keeps every answer, the budget, the
/// consumer's cursor and the next sequence.
#[test]
fn sim_a_durable_runtime_outlives_its_run_table_and_its_quota() -> Sim {
    for seed in 0..4_u64 {
        let guard = TempDir::new()?;
        let path = guard.path().join("long.journal");
        let settings = || bounded(8, 65_536);
        let mut runtime = over(&path, settings()?, succeeding(1..=400))?;
        let mut largest = 0_u64;
        for index in 1..=400_u64 {
            complete(&mut runtime, holder(seed, index), index)?;
            largest = largest.max(std::fs::metadata(&path)?.len());
        }
        assert!(largest <= 1 << 20, "seed {seed}: {largest} bytes");
        assert!(!holds(&runtime, 1), "seed {seed}: the first run retired");
        let watcher = holder(seed, 400);
        let (seen, cursor) = read_from(&mut runtime, watcher, None)?;
        let spent = budgets(&runtime);
        let held = runtime.journal().entries().to_vec();
        drop(runtime);

        let mut restored = over(&path, settings()?, succeeding(401..=401))?;
        assert_eq!(restored.journal().entries(), held, "seed {seed}");
        assert_eq!(budgets(&restored), spent, "seed {seed}: no budget returns");
        answers(&mut restored, seed, 1)?;
        answers(&mut restored, seed, 200)?;
        let resumed = read_from(&mut restored, watcher, Some(cursor))?.0;
        assert!(resumed.is_empty(), "seed {seed}: {resumed:?}");
        assert!(restored.owner().dispatched().is_empty(), "seed {seed}");

        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        let doubled = one(&mut restored, work(holder(seed, 401), 402, 402, 1)?)?;
        assert!(
            matches!(
                doubled.refused(),
                [(_, RuntimeError::DuplicateOperation { .. })]
            ),
            "seed {seed}: a retired operation stays taken: {doubled:?}"
        );
        complete(&mut restored, watcher, 401)?;
        let after = read_from(&mut restored, watcher, None)?.0;
        let last = seen.keys().next_back().copied().ok_or("facts were read")?;
        for (sequence, entry) in &after {
            match seen.get(sequence) {
                Some(known) => assert_eq!(known, entry, "sequence {sequence}"),
                None => assert!(*sequence > last, "seed {seed}: {sequence} given twice"),
            }
        }
        assert!(
            after.keys().any(|sequence| *sequence > last),
            "seed {seed}: the new run's facts are read"
        );
        assert_eq!(
            restored.owner().dispatched(),
            [operation_of(401)],
            "seed {seed}"
        );
        assert!(!rewrite_of(&path).exists(), "seed {seed}");
    }
    Ok(())
}

/// A process killed anywhere in the rewrite leaves either the old file with a
/// partial copy beside it, or the new file. Both restore, and neither sends an
/// effect again.
#[test]
fn sim_a_crash_during_the_rewrite_leaves_one_authoritative_journal() -> Sim {
    for seed in 0..4_u64 {
        let guard = TempDir::new()?;
        let path = guard.path().join("crash.journal");
        // A table of four: the fifth tick starts full and rewrites the file.
        let settings = || bounded(4, 1 << 20);
        let mut runtime = over(&path, settings()?, succeeding(1..=4))?;
        for index in 1..=4_u64 {
            complete(&mut runtime, holder(seed, index), index)?;
        }
        let old = std::fs::read(&path)?;
        runtime.tick()?;
        drop(runtime);
        let new = std::fs::read(&path)?;
        assert!(new.len() < old.len(), "seed {seed}: rewritten smaller");

        for cut in 0..=16_usize {
            let reach = new.len().saturating_mul(cut).div_euclid(16);
            let partial = new.get(..reach).ok_or("a prefix of the rewrite")?;
            std::fs::write(&path, &old)?;
            std::fs::write(rewrite_of(&path), partial)?;
            let restored = over(&path, settings()?, ScriptedOwner::new())?;
            assert!(!rewrite_of(&path).exists(), "seed {seed}: cut {cut}");
            assert!(holds(&restored, 1), "seed {seed}: the old file is whole");
            assert!(restored.owner().dispatched().is_empty(), "cut {cut}");
        }

        // Killed after the rename: the new file is the journal.
        std::fs::write(&path, &new)?;
        let mut renamed = over(&path, settings()?, ScriptedOwner::new())?;
        assert!(!holds(&renamed, 1), "seed {seed}");
        for index in 1..=4_u64 {
            answers(&mut renamed, seed, index)?;
        }
        assert!(renamed.owner().dispatched().is_empty(), "seed {seed}");
    }
    Ok(())
}

/// A rewrite the device refuses ends the tick typed and latches the journal; the
/// file keeps every run, and the next process rewrites it.
#[test]
fn sim_a_refused_rewrite_latches_the_journal_and_loses_nothing() -> Sim {
    for seed in 0..4_u64 {
        let guard = TempDir::new()?;
        let path = guard.path().join("refused.journal");
        let settings = || bounded(2, 1 << 20);
        let mut runtime = over(&path, settings()?, succeeding(1..=2))?;
        complete(&mut runtime, holder(seed, 1), 1)?;
        complete(&mut runtime, holder(seed, 2), 2)?;
        let old = std::fs::read(&path)?;
        // A directory where the rewrite goes: the device refuses to make it.
        std::fs::create_dir(rewrite_of(&path))?;
        let refused = runtime.tick();
        assert!(
            matches!(refused, Err(RuntimeError::Durable(_))),
            "seed {seed}: {refused:?}"
        );
        let after = runtime.submit(command(holder(seed, 3), 3)?);
        assert!(
            matches!(after, Err(RuntimeError::Durable(_))),
            "seed {seed}: latched: {after:?}"
        );
        assert_eq!(std::fs::read(&path)?, old, "seed {seed}: the file is whole");
        drop(runtime);
        std::fs::remove_dir(rewrite_of(&path))?;

        let mut restored = over(&path, settings()?, succeeding(3..=3))?;
        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        complete(&mut restored, holder(seed, 3), 3)?;
        answers(&mut restored, seed, 1)?;
        assert_eq!(
            restored.owner().dispatched(),
            [operation_of(3)],
            "seed {seed}"
        );
    }
    Ok(())
}
