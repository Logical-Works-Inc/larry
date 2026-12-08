//! Fixtures shared by the E71 fence falsifiers (`fence.rs`, `fence_recovery.rs`): fence
//! settings and the work items every probe submits. The clock a test moves by hand is the
//! estate's virtual clock (`support::clock`): a clone held by the test shares the runtime's
//! counter, so "time passed" is an `advance`, never a wait (larry#74).

use std::time::Duration;

use lgwks_larry::contracts::authority::{Scope, SecurityEpoch};
use lgwks_larry::contracts::command::Command;
use lgwks_larry::contracts::effect::{EffectOutcome, ReconciliationStrategy};
use lgwks_larry::contracts::ids::OperationId;
use lgwks_larry::contracts::replay::ValiditySnapshot;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::{EffectPhase, ProjectionBackend};
use lgwks_larry::runtime::{Runtime, RuntimeSettings};

use crate::support::{
    Client, TestRuntime, clock, command_id, epoch, operation, proposal, run, settings, submit,
    tenant,
};

/// Settings whose fence permits `bound` mutating reaches between
/// authentications and stands at `at_epoch`.
pub(crate) fn settings_at(
    at_epoch: SecurityEpoch,
    bound: u32,
) -> Result<RuntimeSettings, Box<dyn std::error::Error>> {
    let mut base = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    base.security_epoch = at_epoch;
    base.offline_dispatch_bound = bound;
    Ok(base)
}

/// [`settings_at`] with authority validity far enough out that the E30 expiry
/// check cannot confound a probe that deliberately moves the clock by a year.
pub(crate) fn settings_that_outlive_a_year(
    at_epoch: SecurityEpoch,
    bound: u32,
) -> Result<RuntimeSettings, Box<dyn std::error::Error>> {
    let mut base = settings_at(at_epoch, bound)?;
    base.validity = ValiditySnapshot::new(
        epoch()?
            .checked_add(Duration::from_secs(10 * 365 * 24 * 3_600))
            .ok_or("fixture validity overflow")?,
    );
    Ok(base)
}

/// A `Submit` for one file-read effect, in `run_byte`'s run.
///
/// Each run admits one effect and walks its own lifecycle, so a test that
/// needs several effects open at once gives each its own run.
///
/// # Errors
///
/// Returns the contract's ordering error for an over-long causal-parent list,
/// which cannot happen here but is not silently discarded.
pub(crate) fn work_in(
    run_byte: u8,
    id: u8,
    op: OperationId,
    strategy: ReconciliationStrategy,
) -> Result<Command, Box<dyn std::error::Error>> {
    let body = proposal(
        run(run_byte),
        tenant(run_byte),
        op,
        &[Scope::FileRead],
        5,
        strategy,
    );
    submit(command_id(id), &body)
}

/// [`work_in`] for run 1.
///
/// # Errors
///
/// As [`work_in`].
pub(crate) fn work(
    id: u8,
    op: OperationId,
    strategy: ReconciliationStrategy,
) -> Result<Command, Box<dyn std::error::Error>> {
    work_in(1, id, op, strategy)
}

/// A retry-safe effect with an ambiguous outcome stays open, which is the state
/// the retry falsifiers below start from.
///
/// Returns the runtime and the journal-independent fact that the effect is
/// open, so a caller cannot accidentally assert on a resolved effect.
pub(crate) fn open_retry_safe_effect(
    bound: u32,
) -> Result<(TestRuntime, OperationId), Box<dyn std::error::Error>> {
    let mut rt = runtime_at(SecurityEpoch::INITIAL, bound, ScriptedOwner::new())?;
    rt.submit(work(
        1,
        operation(1),
        ReconciliationStrategy::IdempotentRetrySafe,
    )?)?;
    let tick = rt.tick()?;
    assert_eq!(
        tick.authorized(),
        &[operation(1)],
        "the fixture must reserve the intended operation"
    );
    assert_eq!(
        rt.projection().effect_phase(operation(1)),
        Some(EffectPhase::Observed {
            outcome: EffectOutcome::Unknown {
                operation: operation(1)
            }
        }),
        "an ambiguous outcome under a retry-safe strategy must stay open"
    );
    Ok((rt, operation(1)))
}

/// A runtime over `owner` whose fence stands at `at_epoch` and permits `bound` reaches.
pub(crate) fn runtime_at(
    at_epoch: SecurityEpoch,
    bound: u32,
    owner: ScriptedOwner,
) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    Ok(Runtime::new(
        settings_at(at_epoch, bound)?,
        owner,
        clock()?,
    )?)
}

/// Every fixture here builds what it names, in both test binaries that share it.
#[test]
fn fence_kit_fixtures_build_what_they_name() -> Result<(), Box<dyn std::error::Error>> {
    let held = clock()?;
    let placed = held.now();
    held.advance(Duration::from_secs(60))?;
    assert_eq!(
        held.now().checked_sub(placed),
        Some(Duration::from_secs(60)),
        "an advance moves the held clock by exactly its step"
    );
    let manual: TestRuntime = Runtime::new(
        settings_that_outlive_a_year(SecurityEpoch::new(2), 3)?,
        ScriptedOwner::new(),
        held,
    )?;
    assert_eq!(manual.fence().epoch()?, SecurityEpoch::new(2));
    assert_eq!(manual.fence().offline_bound()?, 3);
    assert_eq!(
        work_in(2, 2, operation(2), ReconciliationStrategy::Queryable)?.id(),
        command_id(2)
    );
    let (open, op) = open_retry_safe_effect(64)?;
    assert_eq!(op, operation(1));
    assert_eq!(open.owner().dispatched(), &[operation(1)]);
    assert_eq!(
        runtime_at(SecurityEpoch::new(5), 0, ScriptedOwner::new())?
            .fence()
            .epoch()?,
        SecurityEpoch::new(5)
    );
    Ok(())
}
