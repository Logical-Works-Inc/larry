//! The revocation fence against a plain reference model (E71, D48, larry#76).
//!
//! Source: the fence's own contract in `runtime/fence.rs` (an epoch never moves back and never
//! wraps, a withdrawal by name is idempotent and is accepted even when it is late, a report past
//! the last epoch closes the fence for good) and the estate's total-order rule for a security
//! epoch. Requirement proved: whatever order an authority layer calls the fence in, it answers
//! as a ten-line model of that contract does, so a change of the broker underneath it (a crate
//! rename, a bump) cannot move a refusal, an epoch or a withdrawal without a test saying so.

use crate::support;

use std::collections::BTreeSet;

use lgwks_larry::contracts::authority::SecurityEpoch;
use lgwks_larry::runtime::{FenceError, RevocationFence};
use lgwks_std::seeded::Seeded;

use support::operation;

/// Fallible test outcome.
type Outcome = Result<(), Box<dyn std::error::Error>>;

/// The last epoch a fence can hold: its successor is the generation `u64::MAX`.
const LAST_HELD: u64 = u64::MAX - 1;

/// The operations the drive names, so a sticky withdrawal is read for each.
const OPERATIONS: [u8; 6] = [1, 2, 3, 4, 5, 6];

/// What the fence's contract says, and nothing else.
struct Model {
    /// The epoch the fence stands at.
    epoch: u64,
    /// Whether a report past the last epoch closed it.
    closed: bool,
    /// The operations withdrawn by name.
    revoked: BTreeSet<u8>,
}

impl Model {
    /// A fence that has just started at `epoch`.
    fn at(epoch: u64) -> Self {
        Self {
            epoch,
            closed: false,
            revoked: BTreeSet::new(),
        }
    }

    /// The answer of withdrawing `named`: whether this call withdrew it.
    fn revoke(&mut self, named: u8) -> bool {
        self.revoked.insert(named)
    }

    /// The answer of advancing.
    fn advance(&mut self) -> Result<u64, FenceError> {
        if self.closed {
            return Err(FenceError::Closed);
        }
        if self.epoch >= LAST_HELD {
            return Err(FenceError::EpochExhausted);
        }
        self.epoch = self.epoch.saturating_add(1);
        Ok(self.epoch)
    }

    /// The answer of an authority source reporting `reported`.
    fn authenticate(&mut self, reported: u64) -> Result<u64, FenceError> {
        if reported == u64::MAX {
            let was_open = !self.closed;
            self.closed = true;
            return Err(if was_open {
                FenceError::EpochExhausted
            } else {
                FenceError::Closed
            });
        }
        if self.closed {
            return Err(FenceError::Closed);
        }
        self.epoch = self.epoch.max(reported);
        Ok(self.epoch)
    }
}

/// An epoch the report draws: the edges, the neighbours of where the fence stands, a small one.
fn reported(rng: &mut Seeded, standing: u64) -> Result<u64, Box<dyn std::error::Error>> {
    Ok(match rng.index(8)? {
        0 => 0,
        1 => standing.saturating_sub(1),
        2 => standing,
        3 => standing.saturating_add(1),
        4 => u64::MAX,
        5 => LAST_HELD,
        6 => LAST_HELD.saturating_sub(1),
        _ => rng.below(16)?,
    })
}

/// The epochs a fence starts at: far from the top, beside it and at it.
fn start(rng: &mut Seeded) -> Result<u64, Box<dyn std::error::Error>> {
    Ok(match rng.index(5)? {
        0 => 0,
        1 => rng.below(1_000)?,
        2 => LAST_HELD.saturating_sub(rng.below(3)?),
        3 => LAST_HELD,
        _ => 7,
    })
}

/// Story: an authority layer retries every call in a hostile order on a fence that may sit one
/// step from the top of the epoch space. Whatever it calls, the
/// fence answers as the model does, never stands lower than it did, never un-withdraws, and never
/// spends offline authority it was not asked to spend.
#[test]
fn sim_fence_answers_as_its_model_over_hostile_call_orders() -> Outcome {
    for seed in 0_u64..256 {
        let mut rng = Seeded::from_seed(seed);
        let first = start(&mut rng)?;
        let bound = u32::try_from(rng.below(5)?)?;
        let mut model = Model::at(first);
        let mut fence = RevocationFence::new(SecurityEpoch::new(first), bound)?;
        let mut floor = first;
        for step in 0..48_u32 {
            let what = format!("seed {seed} step {step}");
            match rng.index(4)? {
                0 => {
                    let named = *OPERATIONS
                        .get(rng.index(OPERATIONS.len())?)
                        .ok_or("an operation")?;
                    let fresh = model.revoke(named);
                    assert_eq!(
                        fence.revoke(operation(named)),
                        Ok(fresh),
                        "{what}: a withdrawal says whether it was the one"
                    );
                }
                1 => {
                    let expected = model.advance();
                    let answered = fence.advance_epoch().map(SecurityEpoch::value);
                    assert_eq!(answered, expected, "{what}: advance");
                }
                2 => {
                    let report = reported(&mut rng, model.epoch)?;
                    let expected = model.authenticate(report);
                    let answered = fence
                        .authenticate(SecurityEpoch::new(report))
                        .map(SecurityEpoch::value);
                    assert_eq!(answered, expected, "{what}: a report of {report}");
                }
                _ => {
                    // A read changes nothing, however often it is made.
                    for _ in 0..3 {
                        assert_eq!(
                            fence.epoch().map(SecurityEpoch::value),
                            Ok(model.epoch),
                            "{what}: a read"
                        );
                    }
                }
            }
            let stands = fence.epoch()?.value();
            assert_eq!(stands, model.epoch, "{what}: where the fence stands");
            assert!(stands >= floor, "{what}: the epoch never goes back");
            floor = stands;
            for named in OPERATIONS {
                assert_eq!(
                    fence.is_revoked(operation(named)),
                    model.revoked.contains(&named),
                    "{what}: operation {named} is withdrawn only when it was named"
                );
            }
            assert_eq!(
                fence.offline_bound(),
                Ok(bound),
                "{what}: the ceiling is kept"
            );
            assert_eq!(
                fence.offline_spent(),
                Ok(0),
                "{what}: no reach was made, so nothing is spent"
            );
        }
    }
    Ok(())
}

/// Story: the host is started with the epoch the authority source reported when it saturated.
/// The space has no generation past the last, so the fence is never built there, and the one
/// below it is built, holds, and then refuses to advance without moving.
#[test]
fn sim_fence_is_never_built_past_the_last_epoch_and_does_not_wrap_beside_it() -> Outcome {
    let past = SecurityEpoch::new(LAST_HELD)
        .successor()
        .ok_or("the last held epoch has a successor")?;
    assert_eq!(
        RevocationFence::new(past, 3).map(|_| ()),
        Err(FenceError::EpochExhausted),
        "no generation stands past the last epoch"
    );
    let mut fence = RevocationFence::new(SecurityEpoch::new(LAST_HELD), 3)?;
    for round in 0..16_u32 {
        assert_eq!(
            fence.advance_epoch().map(SecurityEpoch::value),
            Err(FenceError::EpochExhausted),
            "round {round}: the top does not wrap"
        );
        assert_eq!(
            fence.epoch().map(SecurityEpoch::value),
            Ok(LAST_HELD),
            "round {round}: and does not move"
        );
    }
    assert_eq!(
        fence
            .authenticate(SecurityEpoch::new(0))
            .map(SecurityEpoch::value),
        Ok(LAST_HELD),
        "a replayed old snapshot is absorbed at the top"
    );
    assert_eq!(
        fence.revoke(operation(9)),
        Ok(true),
        "a withdrawal at the top is taken"
    );
    assert_eq!(fence.revoke(operation(9)), Ok(false), "and is idempotent");
    Ok(())
}
