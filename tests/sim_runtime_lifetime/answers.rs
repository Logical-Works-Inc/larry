//! larry#786: the answers of retired runs are rows beside the journal. The
//! journal file seals them, so a crash between the rows and the rename restores,
//! rows that are gone or changed are refused, and a clone writes only its own.

use std::path::Path;

use super::file::bounded;
use super::file::{over, rows_of, whole_beside};
use super::*;

/// The tenant of the `index`th run under `seed`.
fn holder(seed: u64, index: u64) -> TenantId {
    tenant(drawn(seed, index))
}

/// Four runs fill the table and the next tick retires them into one batch.
fn retire_four(runtime: &mut TestRuntime, seed: u64, first: u64) -> Sim {
    for index in first..first.saturating_add(4) {
        complete(runtime, holder(seed, index), index)?;
    }
    runtime.tick()?;
    assert!(!holds(runtime, first), "seed {seed}: run {first} retired");
    Ok(())
}

/// Every run of `indices` still answers its owner as completed.
fn completed(runtime: &TestRuntime, seed: u64, indices: std::ops::RangeInclusive<u64>) -> Sim {
    for index in indices {
        assert_eq!(
            runtime.status(holder(seed, index), run_of(index))?,
            Some(RunState::Completed),
            "seed {seed}: run {index}"
        );
    }
    Ok(())
}

/// A retired run answers its owner from the store and nobody else, an unknown
/// run answers nothing, and a restart changes neither. The database is readable
/// by its owner alone.
#[test]
fn sim_a_retired_status_answers_its_owner_only() -> Sim {
    for seed in 0..4_u64 {
        let guard = TempDir::new()?;
        let path = guard.path().join("status.journal");
        let mut runtime = over(&path, bounded(4, 1 << 20)?, succeeding(1..=4))?;
        retire_four(&mut runtime, seed, 1)?;
        for restarted in [false, true] {
            if restarted {
                drop(runtime);
                runtime = over(&path, bounded(4, 1 << 20)?, ScriptedOwner::new())?;
            }
            completed(&runtime, seed, 1..=4)?;
            for index in 1..=4_u64 {
                let stranger = tenant(drawn(seed, index) % 16 + 1);
                let refused = runtime.status(stranger, run_of(index));
                assert!(
                    matches!(refused, Err(RuntimeError::RunTenantMismatch { .. })),
                    "seed {seed}: {refused:?}"
                );
            }
            assert_eq!(runtime.status(holder(seed, 9), run_of(9))?, None);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(rows_of(&path))?.permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "seed {seed}");
        }
        #[cfg(windows)]
        drop(lgwks_std::fs::private::open_file(rows_of(&path))?);
    }
    Ok(())
}

/// A process killed after a batch commits and before the file is renamed leaves
/// the old file and the extra rows. The restore drops the rows, keeps every
/// earlier answer, still holds the runs and retires them again.
#[test]
fn sim_a_crash_between_the_rows_and_the_rename_restores() -> Sim {
    for seed in 0..4_u64 {
        let guard = TempDir::new()?;
        let path = guard.path().join("between.journal");
        let settings = || bounded(4, 1 << 20);
        let filled = |path: &Path| -> Sim<TestRuntime> {
            let mut runtime = over(path, settings()?, succeeding(1..=8))?;
            retire_four(&mut runtime, seed, 1)?;
            for index in 5..=8_u64 {
                complete(&mut runtime, holder(seed, index), index)?;
            }
            Ok(runtime)
        };
        let mut runtime = filled(&path)?;
        let old = whole_beside(&path, |twin| filled(twin).map(drop))?;
        runtime.tick()?;
        drop(runtime);
        std::fs::write(&path, &old)?;

        let mut restored = over(&path, settings()?, ScriptedOwner::new())?;
        assert!(holds(&restored, 5), "seed {seed}: the old file holds it");
        completed(&restored, seed, 1..=8)?;
        restored.tick()?;
        assert!(!holds(&restored, 5), "seed {seed}: retired again");
        completed(&restored, seed, 1..=8)?;
        drop(restored);

        let again = over(&path, settings()?, ScriptedOwner::new())?;
        completed(&again, seed, 1..=8)?;
        assert!(again.owner().dispatched().is_empty(), "seed {seed}");
    }
    Ok(())
}

/// Rows the file sealed that are missing, removed or changed are refused typed:
/// a replay is never admitted for want of its answer.
#[test]
fn sim_missing_or_altered_retired_rows_are_refused() -> Sim {
    // `None` takes the database away.
    let changes = [
        None,
        Some("DELETE FROM answers WHERE kind = 1"),
        Some("UPDATE answers SET tenant = zeroblob(16) WHERE kind = 0"),
        Some("UPDATE answers SET batch = batch + 1 WHERE kind = 2"),
    ];
    for (seed, change) in (0_u64..).zip(changes) {
        let guard = TempDir::new()?;
        let path = guard.path().join("altered.journal");
        let mut runtime = over(&path, bounded(4, 1 << 20)?, succeeding(1..=4))?;
        retire_four(&mut runtime, seed, 1)?;
        drop(runtime);
        match change {
            None => std::fs::remove_file(rows_of(&path))?,
            Some(change) => {
                let rows = lgwks_deps::sqlite::open(&rows_of(&path))?;
                assert!(rows.execute(change, [])? > 0, "{change}");
            }
        }
        let reopened = Journal::open(&path, 65_536, &JOURNAL_KEY);
        let Err(refused) = reopened else {
            return Err(format!("{change:?}: the altered rows were accepted").into());
        };
        assert!(
            matches!(refused, RuntimeError::RetiredUnproven { batch: 1 }),
            "{change:?}: {refused:?}"
        );
        assert!(refused.refuses_the_record(), "{change:?}");
    }
    Ok(())
}

/// A clone reads the answers it was taken with and writes its own: what it
/// retires is not seen by the journal it came from, which goes on retiring.
#[test]
fn sim_a_cloned_journal_retires_into_rows_of_its_own() -> Sim {
    for seed in 0..4_u64 {
        let mut runtime: TestRuntime =
            Runtime::new(bounded(4, 1 << 20)?, succeeding(1..=12), clock()?)?;
        retire_four(&mut runtime, seed, 1)?;

        let mut copy: TestRuntime = restore(
            bounded(4, 1 << 20)?,
            succeeding(21..=24),
            clock()?,
            runtime.journal().clone(),
        )?;
        copy.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        completed(&copy, seed, 1..=4)?;
        retire_four(&mut copy, seed, 21)?;
        completed(&copy, seed, 21..=24)?;

        completed(&runtime, seed, 1..=4)?;
        assert_eq!(runtime.status(holder(seed, 21), run_of(21))?, None);
        // The original goes on to batches the clone's rows would sit under.
        retire_four(&mut runtime, seed, 5)?;
        retire_four(&mut runtime, seed, 9)?;
        completed(&runtime, seed, 1..=12)?;
        completed(&copy, seed, 1..=4)?;
        completed(&copy, seed, 21..=24)?;
        assert_eq!(copy.status(holder(seed, 5), run_of(5))?, None);
    }
    Ok(())
}
