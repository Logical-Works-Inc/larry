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
pub(super) fn bounded(runs: usize, quota: usize) -> Sim<RuntimeSettings> {
    let mut bounded = holding(runs)?;
    bounded.max_tenants = 16;
    bounded.journal_bytes = quota;
    Ok(bounded)
}

/// The runtime restored from the journal file at `path`.
pub(super) fn over(
    path: &Path,
    settings: RuntimeSettings,
    owner: ScriptedOwner,
) -> Sim<TestRuntime> {
    let journal = Journal::open(path, settings.journal_capacity, &JOURNAL_KEY)?;
    Ok(restore(settings, owner, clock()?, journal)?)
}

/// Where the rewrite of the journal at `path` is made before it takes its place.
#[cfg(unix)]
fn rewrite_of(path: &Path) -> PathBuf {
    let mut next = path.as_os_str().to_os_string();
    next.push(".next");
    PathBuf::from(next)
}

/// The database of retired answers beside the journal at `path`.
pub(super) fn rows_of(path: &Path) -> PathBuf {
    let mut beside = path.as_os_str().to_os_string();
    beside.push(".retired");
    PathBuf::from(beside)
}

/// Every sealed answer and refusal of the retired `index`th run.
#[cfg(unix)]
fn answers(runtime: &mut TestRuntime, seed: u64, index: u64) -> Sim {
    let owner = holder(seed, index);
    assert_eq!(
        runtime.status(owner, run_of(index))?,
        Some(RunState::Completed),
        "seed {seed}: run {index}"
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

/// Admits `batch` through the one door with one sync, each command under its own
/// tenant's headless offer, answered in its order.
fn submit_batch(runtime: &mut TestRuntime, batch: Vec<Command>) -> Sim<Vec<Admission>> {
    let offers: Vec<_> = batch
        .iter()
        .map(|command| support::headless(command.tenant()))
        .collect();
    let items = offers
        .iter()
        .zip(batch)
        .map(|(offer, command)| (offer, command, None))
        .collect();
    Ok(runtime.submit_protocol_all(items)?)
}

/// What each of the sixteen tenants still has to spend.
#[cfg(unix)]
fn budgets(runtime: &TestRuntime) -> Vec<u64> {
    (1..=16_u8)
        .map(|byte| runtime.remaining_budget(tenant(byte)))
        .collect()
}

/// The bytes of the journal at `path` while its runtime holds it. Windows lets no other handle
/// read them, so `write` makes the same history again beside it, and where the held file can be
/// read the two are the same.
#[cfg(unix)]
pub(super) fn whole_beside(path: &Path, write: impl FnOnce(&Path) -> Sim) -> Sim<Vec<u8>> {
    let twin = path.with_extension("twin");
    write(&twin)?;
    let bytes = std::fs::read(&twin)?;
    if cfg!(unix) {
        assert_eq!(std::fs::read(path)?, bytes, "the twin is the held file");
    }
    Ok(bytes)
}

/// A durable runtime runs far more work than its table and its byte quota hold,
/// the file stays small, and a restart keeps every answer, the budget, the
/// consumer's cursor and the next sequence.
#[cfg(unix)]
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
#[cfg(unix)]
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
        let old = whole_beside(&path, |twin| {
            let mut runtime = over(twin, settings()?, succeeding(1..=4))?;
            for index in 1..=4_u64 {
                complete(&mut runtime, holder(seed, index), index)?;
            }
            Ok(())
        })?;
        runtime.tick()?;
        drop(runtime);
        let new = std::fs::read(&path)?;
        assert!(new.len() < old.len(), "seed {seed}: rewritten smaller");
        // The rows are committed before the rewrite starts (larry#786), so
        // every one of these crashes leaves them.
        let rows = std::fs::read(rows_of(&path))?;

        for cut in 0..=16_usize {
            let reach = new.len().saturating_mul(cut).div_euclid(16);
            let partial = new.get(..reach).ok_or("a prefix of the rewrite")?;
            std::fs::write(rows_of(&path), &rows)?;
            std::fs::write(&path, &old)?;
            std::fs::write(rewrite_of(&path), partial)?;
            let restored = over(&path, settings()?, ScriptedOwner::new())?;
            assert!(!rewrite_of(&path).exists(), "seed {seed}: cut {cut}");
            assert!(holds(&restored, 1), "seed {seed}: the old file is whole");
            assert!(restored.owner().dispatched().is_empty(), "cut {cut}");
        }

        // Killed after the rename: the new file is the journal.
        std::fs::write(rows_of(&path), &rows)?;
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
#[cfg(unix)]
#[test]
fn sim_a_refused_rewrite_latches_the_journal_and_loses_nothing() -> Sim {
    for seed in 0..4_u64 {
        let guard = TempDir::new()?;
        let path = guard.path().join("refused.journal");
        let settings = || bounded(2, 1 << 20);
        let mut runtime = over(&path, settings()?, succeeding(1..=2))?;
        complete(&mut runtime, holder(seed, 1), 1)?;
        complete(&mut runtime, holder(seed, 2), 2)?;
        let old = whole_beside(&path, |twin| {
            let mut runtime = over(twin, settings()?, succeeding(1..=2))?;
            complete(&mut runtime, holder(seed, 1), 1)?;
            complete(&mut runtime, holder(seed, 2), 2)
        })?;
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
        drop(runtime);
        assert_eq!(std::fs::read(&path)?, old, "seed {seed}: the file is whole");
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

/// Over a hundred thousand runs of sixteen tenants on one journal file: the open
/// history stays within a table, memory growth is printed and bounded, and the
/// file stays under the store's ceiling. Each tick's 64 commands enter as one
/// batch with one sync (larry#817), and the tick runs one effect and refuses the
/// rest for its operation, so the device syncs 3,200 times, not 104,000; every
/// run still enters the file and leaves it.
#[test]
fn sim_a_hundred_thousand_runs_on_one_journal_file_stay_flat() -> Sim {
    // A batch divides the table, so a full table is always met at a tick's start.
    let (ticks, batch) = (1_600_u64, 64_u64);
    let runs = ticks.saturating_mul(batch);
    let seed = 0x0792_u64;
    let guard = TempDir::new()?;
    let path = guard.path().join("flat.journal");
    let settings = bounded(1_024, 1 << 27)?;
    let first_of = |tick: u64| tick.saturating_mul(batch).saturating_add(1);
    let owner =
        ScriptedOwner::scripted((0..ticks).map(|tick| succeeded(operation_of(first_of(tick)))));
    let mut runtime = over(&path, settings, owner)?;
    let (mut early, mut peak, mut largest) = (0_u64, 0_u64, 0_u64);
    for tick in 0..ticks {
        let first = first_of(tick);
        let mut batch = vec![command(holder(seed, first), first)?];
        for index in first.saturating_add(1)..first_of(tick.saturating_add(1)) {
            // The first run's operation: taken for as long as the journal lives.
            batch.push(work(holder(seed, index), index, index, 1)?);
        }
        for (index, answer) in (first..).zip(submit_batch(&mut runtime, batch)?) {
            answer.map_err(|refused| format!("tick {tick}: run {index}: {refused}"))?;
        }
        let report = runtime.tick()?;
        assert_eq!(report.receipts().len(), 1, "tick {tick}: {report:?}");
        let taken = report
            .refused()
            .iter()
            .filter(|refused| matches!(refused.1, RuntimeError::DuplicateOperation { .. }))
            .count();
        assert_eq!(
            (taken, report.refused().len()),
            (63, 63),
            "tick {tick}: each other run is refused for the operation"
        );
        if tick % 16 == 15 {
            largest = largest.max(std::fs::metadata(&path)?.len());
            if rss::due(tick.saturating_add(1), 160) {
                peak = peak.max(resident()?);
                if tick < ticks.div_euclid(10) {
                    early = peak;
                }
            }
        }
    }
    let mut log = rows_of(&path).into_os_string();
    log.push("-wal");
    writeln!(
        std::io::stdout().lock(),
        "journal file: {runs} runs; rss peak {early} KiB at a tenth and {peak} KiB at the end; \
         largest file {largest} bytes; {} entries held; retired rows {} bytes and a log of {} bytes",
        runtime.journal().len(),
        std::fs::metadata(rows_of(&path))?.len(),
        std::fs::metadata(log)?.len()
    )?;
    assert_eq!(runtime.owner().dispatched().len(), 1_600);
    assert!(!holds(&runtime, 2), "a refused run left the file");
    assert_eq!(
        runtime.status(holder(seed, 2), run_of(2))?,
        Some(RunState::Draft)
    );
    assert!(runtime.journal().len() <= 16_384, "history is bounded");
    assert!(largest <= 64 << 20, "{largest} bytes");
    assert!(
        peak.saturating_sub(early) <= FLAT_KIB,
        "rss grew from {early} KiB to {peak} KiB"
    );
    assert_eq!(
        runtime.status(holder(seed, 1), run_of(1))?,
        Some(RunState::Completed),
        "the first run still answers"
    );
    Ok(())
}
