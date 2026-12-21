//! larry#768: a host starts a new admission lease before each further effect it submits.
//!
//! Requirement proved: a renewed lease ends exactly one configured lease past the clock's
//! reading, under the runtime's own skew allowance, however far the clock moved since the
//! runtime was built. Source: OWASP ASVS 4.0.3 section 4.2.1 (authority is judged at the
//! action's boundary, not once at entry).

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use lgwks_larry::contracts::authority::{BudgetUnit, Scope};
use lgwks_larry::contracts::replay::{CapabilitySnapshot, PolicySnapshot, ValiditySnapshot};
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::FoldProjection;
use lgwks_larry::runtime::{Runtime, RuntimeSettings};
use lgwks_runtime::kernel::clock::Clock;

/// The instant the runtime is built at, in seconds since 1970.
const BUILT: u64 = 1_700_000_000;

#[test]
fn sim_a_renewed_lease_ends_one_lease_after_the_clock() -> Result<(), RuntimeError> {
    for seed in 0..64_u64 {
        let scopes = BTreeSet::from([Scope::ProcessSpawn]);
        let mut settings = RuntimeSettings::with_defaults(
            PolicySnapshot::new(1, scopes.clone()),
            CapabilitySnapshot::new(scopes),
            ValiditySnapshot::new(SystemTime::UNIX_EPOCH),
            BudgetUnit::Requests,
            1,
        );
        settings.skew_bound = Duration::from_secs(seed.rem_euclid(5));
        let lease = settings.lease;
        let skew = settings.skew_bound;
        let clock = Clock::virtual_at(Duration::from_secs(BUILT));
        let mut runtime: Runtime<FoldProjection, _> =
            Runtime::new(settings, ScriptedOwner::new(), clock.clone())?;
        let moved = Duration::from_secs(seed.saturating_mul(61).saturating_add(1));
        assert!(clock.advance(moved).is_ok(), "seed {seed}");
        let read = Duration::from_secs(BUILT).saturating_add(moved);
        let expected = SystemTime::UNIX_EPOCH
            .checked_add(read.saturating_add(lease))
            .ok_or(RuntimeError::ClockOutOfRange { elapsed: read })?;
        assert_eq!(runtime.renew_validity()?, expected, "seed {seed}");
        assert_eq!(
            runtime.settings().validity,
            ValiditySnapshot::with_skew(expected, skew),
            "seed {seed}: the next admission is judged against it"
        );
    }
    Ok(())
}
