//! An effect payload far past the 64 KiB identity-field bound, on the real
//! runtime path: display, the door, the reduce and the owner's reach (larry#481).
//!
//! Source: E65 (what the person saw is what runs) and the incremental mode of the
//! BLAKE3 specification, section 2, which hashes an input of any length in
//! constant memory. Requirement proved: a ten MiB payload binds and runs once,
//! and one changed byte is refused as a changed payload wherever it changes.
//! One seed draws the payload, the size of the owner's reads and the byte changed.

/// The client of the runtime's one ingress and the command builders.
mod support;

/// The atomic-compare-and-dispatch owner double.
#[path = "support/atomic.rs"]
mod atomic;

use std::time::Duration;

use atomic::{AtomicOwner, LargePayload, holder};
use lgwks_larry::contracts::authority::{Budget, BudgetUnit, Grant, Scope};
use lgwks_larry::contracts::binding::{BindingError, BindingField};
use lgwks_larry::contracts::command::Command;
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::runtime::Runtime;
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::projection::{FoldProjection, ProjectionBackend};
use support::{Client, admitted};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The runtime over the owner of a large payload.
type LargeRuntime = Runtime<FoldProjection, AtomicOwner>;

/// Bytes of the payload each journey binds.
const PAYLOAD: usize = 10 * 1_048_576;

/// Seeded journeys of each kind.
const SEEDS: u64 = 4;

/// A seeded stream (SplitMix64), the one source of every varying choice.
fn mix(seed: u64) -> u64 {
    let mut value = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

/// `value` reduced below `bound`, as an index.
fn below(value: u64, bound: usize) -> TestResult<usize> {
    let reduced = value
        .checked_rem(u64::try_from(bound)?)
        .ok_or("an empty range")?;
    Ok(usize::try_from(reduced)?)
}

/// A runtime whose owner binds a seeded large payload and changes one byte of it
/// at observation `change_on` (zero: never).
fn runtime(seed: u64, change_on: u64) -> TestResult<LargeRuntime> {
    let mut owner = AtomicOwner::new(seed, change_on);
    owner.large = Some(LargePayload {
        bytes: mix(seed)
            .to_be_bytes()
            .iter()
            .copied()
            .cycle()
            .take(PAYLOAD)
            .collect(),
        piece: below(mix(seed ^ 1), 262_144)?.saturating_add(1_024),
        changed_at: below(mix(seed ^ 2), PAYLOAD)?,
    });
    let scopes = [Scope::FileWrite];
    Ok(Runtime::new(
        support::settings(&scopes, &scopes, 100)?,
        owner,
        support::clock()?,
    )?)
}

/// One submission and the grant that covers it.
fn command() -> TestResult<(Command, Grant)> {
    let tenant = support::tenant(1);
    let body = support::proposal(
        support::run(2),
        tenant,
        support::operation(3),
        &[Scope::FileWrite],
        1,
        ReconciliationStrategy::RequiresHuman,
    );
    let grant = Grant::new(
        tenant,
        holder(),
        [Scope::FileWrite].into_iter().collect(),
        Budget::new(5, BudgetUnit::Requests),
        support::epoch()?
            .checked_add(Duration::from_secs(1_000))
            .ok_or("grant expiry overflow")?,
        0,
    )?;
    Ok((support::submit(support::command_id(4), &body)?, grant))
}

/// The refusal a changed payload byte earns.
fn is_payload_changed(error: &RuntimeError) -> bool {
    matches!(
        error,
        RuntimeError::Binding(BindingError::Changed {
            field: BindingField::Payload
        })
    )
}

/// Effects the owner ran.
fn ran(runtime: &LargeRuntime) -> usize {
    runtime.owner().executed().len()
}

/// Unchanged: shown, admitted and run once.
fn kept(seed: u64) -> TestResult {
    let mut runtime = runtime(seed, 0)?;
    let (work, grant) = command()?;
    let shown = runtime.display(&work, holder(), std::slice::from_ref(&grant))?;
    runtime.submit_shown(work, Some(shown))?;
    assert_eq!(runtime.tick()?.receipts().len(), 1, "seed {seed}");
    assert_eq!(ran(&runtime), 1, "seed {seed}: run once");
    assert_eq!(runtime.projection().intents().len(), 1, "seed {seed}");
    Ok(())
}

/// One byte changed after the display: the door refuses and journals nothing.
fn changed_before_the_door(seed: u64) -> TestResult {
    let mut runtime = runtime(seed, 2)?;
    let (work, grant) = command()?;
    let shown = runtime.display(&work, holder(), std::slice::from_ref(&grant))?;
    let refused = runtime.submit_shown(work, Some(shown));
    assert!(
        refused.as_ref().is_err_and(is_payload_changed),
        "seed {seed}: {refused:?}"
    );
    assert!(
        runtime.journal().is_empty(),
        "seed {seed}: nothing admitted"
    );
    assert_eq!(ran(&runtime), 0, "seed {seed}");
    Ok(())
}

/// One byte changed after the admission: the tick records the refusal and
/// nothing runs.
fn changed_after_admission(seed: u64) -> TestResult {
    let mut runtime = runtime(seed, 3)?;
    let (work, grant) = command()?;
    let shown = runtime.display(&work, holder(), std::slice::from_ref(&grant))?;
    runtime.submit_shown(work, Some(shown))?;
    let report = runtime.tick()?;
    assert!(
        report
            .refused()
            .iter()
            .any(|entry| is_payload_changed(&entry.1)),
        "seed {seed}: {report:?}"
    );
    assert_eq!(ran(&runtime), 0, "seed {seed}: nothing ran");
    Ok(())
}

#[test]
fn a_ten_mib_payload_binds_and_one_changed_byte_is_payload_changed() -> TestResult {
    for seed in 0..SEEDS {
        kept(seed)?;
        changed_before_the_door(seed)?;
        changed_after_admission(seed)?;
    }
    Ok(())
}
