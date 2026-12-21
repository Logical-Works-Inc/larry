//! Seeded simulations of the per-tenant budget map's bound (larry#864).
//!
//! Source: CWE-770 (uncontrolled resource consumption) and larry#489 (a
//! retirement never gives budget back). Requirement proved: the live budget
//! map holds one counter per tenant with a tracked run, drops it when that
//! tenant's last tracked run retires, and seeds a returning tenant from the
//! spend the journal's retired store keeps.

use std::time::{Duration, SystemTime};

use lgwks_macros::Error;

use crate::contracts::authority::{BudgetUnit, Scope, SecurityEpoch};
use crate::contracts::command::{Command, CommandContent, CommandKind};
use crate::contracts::effect::{EffectOutcome, ReconciliationStrategy};
use crate::contracts::error::CommandError;
use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId};
use crate::contracts::replay::{CapabilitySnapshot, PolicySnapshot, ValiditySnapshot};
use lgwks_runtime::kernel::clock::Clock;

use crate::admitted::admitted;
use crate::runtime::error::RuntimeError;
use crate::runtime::owner::fixture::ScriptedOwner;
use crate::runtime::payload::WorkProposal;
use crate::runtime::projection::FoldProjection;
use crate::runtime::{Runtime, RuntimeSettings};

type Outcome = Result<(), Box<dyn std::error::Error>>;
type Rt = Runtime<FoldProjection, ScriptedOwner>;

/// Why a fixture step refused.
#[derive(Debug, Error)]
enum Fixture {
    #[error("fixture time overflow")]
    TimeOverflow,
    #[error("fixture bound: {0}")]
    Bound(#[from] std::num::TryFromIntError),
    #[error("fixture codec: {0}")]
    Json(#[from] lgwks_std::json::Error),
    #[error("fixture command: {0}")]
    Command(#[from] CommandError),
    #[error("fixture ordering: {0}")]
    Ordering(#[from] crate::contracts::error::OrderingError),
    #[error("fixture runtime: {0}")]
    Runtime(#[from] RuntimeError),
}

/// The instant every runtime here starts at.
const START_SECS: u64 = 1_700_000_000;
/// The run table the budget map is bounded by in the simulation.
const RUN_CAPACITY: u64 = 1_000;
/// One tick's admissions, below the pending set's bound so none waits.
const BATCH: u64 = 250;
/// The tenants the simulation drives, one run each, a whole number of tables.
const TENANTS: u64 = 100_000;
/// One byte of an identity, so each kind's identifiers stay distinct.
const TENANT_TAG: u8 = 0x71;
const RUN_TAG: u8 = 0x72;
const OPERATION_TAG: u8 = 0x73;
const COMMAND_TAG: u8 = 0x74;

fn settings(initial_budget: u64) -> Result<RuntimeSettings, Fixture> {
    let until = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(START_SECS + 3_600))
        .ok_or(Fixture::TimeOverflow)?;
    let mut settings = RuntimeSettings::with_defaults(
        PolicySnapshot::new(1, [Scope::FileRead].into_iter().collect()),
        CapabilitySnapshot::new([Scope::FileRead].into_iter().collect()),
        ValiditySnapshot::new(until),
        BudgetUnit::Requests,
        initial_budget,
    );
    settings.run_capacity = usize::try_from(RUN_CAPACITY)?;
    settings.max_runs_per_tick = usize::try_from(BATCH)?;
    // One tick's host authentication covers the whole batch (E71).
    settings.offline_dispatch_bound = u32::MAX;
    Ok(settings)
}

fn clock() -> Clock {
    Clock::virtual_at(Duration::from_secs(START_SECS))
}

/// Settings for a run table of one row, so each new run retires the last.
fn one_row(initial_budget: u64) -> Result<RuntimeSettings, Fixture> {
    let mut settings = settings(initial_budget)?;
    settings.run_capacity = 1;
    settings.max_runs_per_tick = 1;
    Ok(settings)
}

/// `index` as sixteen bytes under `tag`, so every identity is non-zero, orders
/// by index, and never collides with another kind's.
fn identity(tag: u8, index: u64) -> [u8; 16] {
    let mut bytes = [tag; 16];
    if let Some(tail) = bytes.get_mut(8..) {
        tail.copy_from_slice(&index.to_be_bytes());
    }
    bytes
}

fn tenant(index: u64) -> TenantId {
    admitted(TenantId::from_bytes, identity(TENANT_TAG, index))
}

fn run(index: u64) -> RunId {
    admitted(RunId::from_bytes, identity(RUN_TAG, index))
}

fn operation(index: u64) -> OperationId {
    admitted(OperationId::from_bytes, identity(OPERATION_TAG, index))
}

/// One unit-cost `FileRead` effect under the given run, tenant and operation.
fn proposal(run_index: u64, tenant_index: u64, operation_index: u64) -> WorkProposal {
    WorkProposal::new(
        run(run_index),
        tenant(tenant_index),
        operation(operation_index),
        [Scope::FileRead].into_iter().collect(),
        1,
        BudgetUnit::Requests,
        ReconciliationStrategy::Queryable,
    )
}

/// Admits one submission under its command, run, tenant and operation index.
fn submit_as(
    runtime: &mut Rt,
    command_index: u64,
    run_index: u64,
    tenant_index: u64,
    operation_index: u64,
) -> Result<(), Fixture> {
    let payload = lgwks_std::json::to_vec(&proposal(run_index, tenant_index, operation_index))?
        .into_boxed_slice();
    let command = Command::new(
        admitted(CommandId::from_bytes, identity(COMMAND_TAG, command_index)),
        tenant(tenant_index),
        Vec::new(),
        CommandContent::new(CommandKind::Submit, payload),
    )?;
    runtime.admit(command, None, None)?;
    Ok(())
}

/// Admits one submission whose id, run, tenant and operation share `index`.
fn submit(runtime: &mut Rt, index: u64) -> Result<(), Fixture> {
    submit_as(runtime, index, index, index, index)
}

/// larry#864: 100,000 tenants, one run each, retired. The budget map never
/// holds a counter for a tenant whose last tracked run left, so it stays
/// bounded by the run table instead of growing with tenants ever seen.
#[test]
fn sim_a_retired_tenants_counter_leaves_the_budget_map() -> Outcome {
    let seed = 0x0864_u64;
    let capacity = usize::try_from(RUN_CAPACITY)?;
    let steps = RUN_CAPACITY.div_euclid(BATCH);
    assert_eq!(
        steps.checked_mul(BATCH).ok_or("step overflow")?,
        RUN_CAPACITY,
        "a whole number of ticks fills a table"
    );
    let tables = TENANTS.div_euclid(RUN_CAPACITY);
    assert_eq!(
        tables
            .checked_mul(RUN_CAPACITY)
            .ok_or("table count overflow")?,
        TENANTS,
        "the fixture ends on a full table"
    );
    let mut script = Vec::new();
    for index in 0..TENANTS {
        script.push(EffectOutcome::Succeeded {
            operation: operation(index),
        });
    }
    let mut runtime: Rt = Runtime::new(settings(100)?, ScriptedOwner::scripted(script), clock())?;
    for table in 0..tables {
        let held = table
            .checked_mul(RUN_CAPACITY)
            .ok_or("table start overflow")?;
        for step in 0..steps {
            let first = held
                .checked_add(step.checked_mul(BATCH).ok_or("step start overflow")?)
                .ok_or("batch start overflow")?;
            for offset in 0..BATCH {
                submit(&mut runtime, first.saturating_add(offset))?;
            }
            // A host authenticates once per tick, so the whole batch is inside
            // the offline exposure bound.
            runtime.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
            runtime.tick()?;
            assert!(
                runtime.budgets.len() <= capacity,
                "seed {seed} table {table} step {step}: {} counters over a {capacity}-run table",
                runtime.budgets.len()
            );
            assert!(
                runtime.run_counts.len() <= capacity,
                "seed {seed} table {table} step {step}: {} tenant counts",
                runtime.run_counts.len()
            );
            assert!(
                runtime.budgets.len() <= runtime.run_counts.len(),
                "seed {seed} table {table} step {step}: a counter without a tracked run"
            );
            for counter in runtime.budgets.keys() {
                assert!(
                    runtime.run_counts.contains_key(counter),
                    "seed {seed} table {table} step {step}: an idle tenant keeps a counter"
                );
            }
        }
        // The table is full, so this tick retires all of it and nothing
        // follows: no idle counter survives a retirement.
        runtime.tick()?;
        assert!(
            runtime.budgets.is_empty(),
            "seed {seed} table {table}: {} idle counters after the table retired",
            runtime.budgets.len()
        );
        assert!(
            runtime.run_counts.is_empty(),
            "seed {seed} table {table}: {} idle run counts after the table retired",
            runtime.run_counts.len()
        );
    }
    Ok(())
}

/// larry#864 with larry#489: a tenant whose runs retired and that comes back
/// reads the remainder its retired spend left, not a fresh budget, and a
/// restore keeps that remainder without inventing a counter for a tenant its
/// table no longer tracks.
#[test]
fn a_returning_tenant_reads_the_remainder_its_retired_runs_left() -> Outcome {
    let bounded = one_row(10)?;
    let first = tenant(0);
    let other = tenant(1);
    let mut runtime: Rt = Runtime::new(
        bounded,
        ScriptedOwner::scripted([
            EffectOutcome::Succeeded {
                operation: operation(0),
            },
            EffectOutcome::Succeeded {
                operation: operation(1),
            },
            EffectOutcome::Succeeded {
                operation: operation(2),
            },
        ]),
        clock(),
    )?;
    submit(&mut runtime, 0)?;
    runtime.tick()?;
    assert_eq!(runtime.remaining_budget(first), 9, "one unit spent");

    // Another tenant's run pushes the first out of the one-row table: its
    // counter leaves with it, and the spend stays in the journal's store.
    submit(&mut runtime, 1)?;
    runtime.tick()?;
    assert_eq!(
        runtime.remaining_budget(first),
        9,
        "the retired tenant still reads the remainder it left"
    );
    assert!(
        !runtime.budgets.contains_key(&first),
        "an idle tenant keeps no counter"
    );
    assert_eq!(runtime.remaining_budget(other), 9, "the other run's spend");

    let mut restored: Rt = crate::runtime::restore(
        one_row(10)?,
        ScriptedOwner::new(),
        clock(),
        runtime.journal().clone(),
    )?;
    assert_eq!(
        restored.remaining_budget(first),
        9,
        "a restore keeps the retired remainder"
    );
    assert!(
        !restored.budgets.contains_key(&first),
        "a restore invents no counter for a tenant the table no longer tracks"
    );

    // The tenant comes back: its second run is seeded from what the retired
    // store keeps, so no budget returns (larry#489).
    submit_as(&mut restored, 2, 2, 0, 2)?;
    restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
    restored.tick()?;
    assert_eq!(
        restored.remaining_budget(first),
        8,
        "the returning tenant pays the two units it spent, not a fresh budget"
    );
    assert_eq!(
        restored.remaining_budget(tenant(9)),
        10,
        "a tenant that never ran reads the whole budget"
    );
    Ok(())
}
