//! Seeded sims over the fence's own broker (larry#664).
//!
//! Construction always registers the fence's environment, so only this module
//! can build a fence whose broker holds none. Each such call must fail closed
//! with a typed refusal (CWE-636, E71, ADR 0121). The other sims race two
//! tenants' warrants against withdrawals and the top of the epoch space, and
//! judge every answer against a reference model. One seed drives each run, and
//! the same seed must give the same trace.

use crate::contracts::authority::SecurityEpoch;
use crate::contracts::effect::{EffectIntent, ReconciliationStrategy};
use crate::contracts::error::IdError;
use crate::contracts::ids::{EffectId, OperationId, RunId, TenantId};
use lgwks_runtime::kernel::broker::{Authority, Broker, BrokerError};
use lgwks_std::seeded::Seeded;

use super::{ENVIRONMENT, FenceError, FenceRefusal, LAST_EPOCH, RevocationFence, effect_key};
use crate::admitted::admitted;

/// A fallible sim; a setup failure returns as an error.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// How many seeds each sim replays.
const SEEDS: u64 = 128;
/// How many steps one seeded schedule takes.
const STEPS: u32 = 64;

/// Runs `run` twice for every seed, requires one trace from both, and returns
/// every trace line of every seed.
fn replayed(run: fn(u64) -> Outcome<Vec<String>>) -> Outcome<Vec<String>> {
    let mut lines = Vec::new();
    for seed in 0..SEEDS {
        let first = run(seed)?;
        assert_eq!(run(seed)?, first, "seed {seed}: one seed, one trace");
        lines.extend(first);
    }
    Ok(lines)
}

/// One tenant's operation, its identifiers all the same byte.
fn operation(byte: u8) -> OperationId {
    admitted(OperationId::from_bytes, [byte; 16])
}

/// The intent of tenant `byte`, admitted under `epoch`.
fn intent(byte: u8, epoch: SecurityEpoch) -> EffectIntent {
    EffectIntent::new(
        admitted(EffectId::from_bytes, [byte; 16]),
        operation(byte),
        admitted(RunId::from_bytes, [byte; 16]),
        admitted(TenantId::from_bytes, [byte; 16]),
        ReconciliationStrategy::Queryable,
        epoch,
    )
}

/// What a broker that never held the fence's environment says to a call.
fn unknown() -> String {
    BrokerError::UnknownEnvironment { id: ENVIRONMENT }.to_string()
}

/// A fence over a broker with no environment, restored or not.
fn empty(unconfirmed: Option<u32>) -> RevocationFence {
    RevocationFence {
        broker: Broker::new(),
        unconfirmed,
    }
}

/// Every read of an environment-less fence: no epoch, no withdrawal, and a
/// ceiling only where a restore still holds one.
fn assert_reads_nothing(fence: &RevocationFence, unconfirmed: Option<u32>, seed: u64) {
    let counted = unconfirmed.ok_or(FenceError::Unowned);
    assert_eq!(
        fence.epoch(),
        Err(FenceError::Unowned),
        "seed {seed}: no environment has no epoch"
    );
    assert_eq!(
        fence.offline_bound(),
        counted,
        "seed {seed}: only a restore knows a ceiling"
    );
    assert_eq!(
        fence.offline_spent(),
        counted,
        "seed {seed}: only a restore knows a count"
    );
    assert!(
        !fence.is_revoked(operation(1)),
        "seed {seed}: nothing was withdrawn"
    );
}

/// One seeded order of changes against a fence with no environment.
fn changes_without_an_environment(seed: u64) -> Outcome<Vec<String>> {
    let mut draw = Seeded::from_seed(seed);
    let unconfirmed = match draw.below(2)? {
        0 => None,
        _ => Some(u32::try_from(draw.below(8)?)?),
    };
    let mut fence = empty(unconfirmed);
    let refused = FenceError::Broker { cause: unknown() };
    let mut trace = Vec::new();
    for step in 0..STEPS {
        let (call, answer) = match draw.below(5)? {
            // The zero operation has no identifier (larry#480), so no withdrawal
            // can name it; every other one reaches the broker and is refused.
            0 => match OperationId::from_bytes([u8::try_from(draw.below(4)?)?; 16]) {
                Ok(named) => {
                    let answer = fence.revoke(named).map(drop);
                    assert_eq!(
                        answer,
                        Err(refused.clone()),
                        "seed {seed} step {step}: revoke"
                    );
                    ("revoke", answer)
                }
                Err(cause) => {
                    assert!(
                        matches!(cause, IdError::Nil),
                        "seed {seed} step {step}: the zero operation is refused: {cause}"
                    );
                    ("revoke-zero", Ok(()))
                }
            },
            kind => {
                let (call, answer) = match kind {
                    1 => ("advance", fence.advance_epoch()),
                    2 => (
                        "report",
                        fence.authenticate(SecurityEpoch::new(draw.below(LAST_EPOCH)?)),
                    ),
                    3 => (
                        "report-past-the-end",
                        fence.authenticate(SecurityEpoch::new(LAST_EPOCH)),
                    ),
                    _ => ("report-initial", fence.authenticate(SecurityEpoch::INITIAL)),
                };
                assert_eq!(
                    answer,
                    Err(refused.clone()),
                    "seed {seed} step {step}: {call}"
                );
                (call, answer.map(drop))
            }
        };
        // A refused contact takes up no ceiling.
        assert_reads_nothing(&fence, unconfirmed, seed);
        trace.push(format!("{call}: {answer:?}"));
    }
    Ok(trace)
}

#[test]
fn sim_a_broker_with_no_environment_refuses_every_change_with_its_cause() -> Outcome {
    let lines = replayed(changes_without_an_environment)?;
    for call in [
        "revoke",
        "advance",
        "report:",
        "report-past-the-end",
        "report-initial",
    ] {
        assert!(
            lines.iter().any(|line| line.starts_with(call)),
            "no seed drew {call}"
        );
    }
    Ok(())
}

/// Warrants a healthy fence minted for two tenants, presented to a fence with
/// no environment in a seeded order.
fn reaches_without_an_environment(seed: u64) -> Outcome<Vec<String>> {
    let mut draw = Seeded::from_seed(seed);
    let minting = RevocationFence::new(SecurityEpoch::INITIAL, 4)?;
    let mut held = Vec::new();
    for tenant in [1_u8, 2] {
        let intent = intent(tenant, SecurityEpoch::INITIAL);
        let key = effect_key(&intent, 1)?;
        let warrant = minting.authorize(key, &intent)?;
        held.push((key, intent, warrant));
    }
    let mut fence = empty(match draw.below(2)? {
        0 => None,
        _ => Some(u32::try_from(draw.below(8)?)?),
    });
    let refused = Err(FenceRefusal::Broker { cause: unknown() });
    let mut trace = Vec::new();
    for step in 0..STEPS {
        let &(key, ref intent, ref warrant) = held
            .get(draw.index(held.len())?)
            .ok_or("a drawn tenant holds a warrant")?;
        let (call, answer) = match draw.below(3)? {
            0 => ("mint", fence.authorize(key, intent).map(drop)),
            1 => ("handoff", fence.revalidate(warrant, intent)),
            _ => ("count", fence.spend(warrant, intent)),
        };
        assert_eq!(answer, refused, "seed {seed} step {step}: {call}");
        trace.push(format!("{call} {}: {answer:?}", intent.tenant()));
    }
    assert_eq!(
        minting.offline_spent()?,
        0,
        "seed {seed}: the minting fence counted nothing"
    );
    Ok(trace)
}

#[test]
fn sim_a_broker_with_no_environment_opens_no_reach_for_either_tenant() -> Outcome {
    let lines = replayed(reaches_without_an_environment)?;
    for call in ["mint", "handoff", "count"] {
        assert!(
            lines.iter().any(|line| line.starts_with(call)),
            "no seed drew {call}"
        );
    }
    Ok(())
}

/// One tenant's side of the race: its intent's byte, whether it was withdrawn,
/// and the warrant it holds with the epoch that warrant was admitted under.
struct Side {
    /// The byte every identifier of this tenant repeats.
    byte: u8,
    /// Whether the operation was withdrawn by name.
    withdrawn: bool,
    /// The warrant minted and not yet replaced.
    warrant: Option<(Authority, u64)>,
}

/// The reference model of one fence: what the broker must answer.
struct Model {
    /// The epoch the fence stands at.
    epoch: u64,
    /// The offline ceiling.
    bound: u32,
    /// Reaches counted since the last contact.
    spent: u32,
}

impl Model {
    /// The refusal order the fence documents: withdrawn, then the epoch, then
    /// the offline bound.
    fn verdict(&self, side: &Side, admitted: u64) -> Result<(), FenceRefusal> {
        if side.withdrawn {
            return Err(FenceRefusal::Revoked {
                operation: operation(side.byte),
            });
        }
        let (admitted_at, current) = (SecurityEpoch::new(admitted), SecurityEpoch::new(self.epoch));
        if admitted > self.epoch {
            return Err(FenceRefusal::NeverIssued {
                admitted: admitted_at,
                current,
            });
        }
        if admitted < self.epoch {
            return Err(FenceRefusal::StaleEpoch {
                admitted: admitted_at,
                current,
            });
        }
        if self.spent >= self.bound {
            return Err(FenceRefusal::OfflineExposureExhausted { bound: self.bound });
        }
        Ok(())
    }
}

/// Mints a warrant for `side` at an epoch around the fence's own.
fn mint(
    fence: &RevocationFence,
    model: &Model,
    side: &mut Side,
    draw: &mut Seeded,
    at: &str,
) -> Outcome<String> {
    let admitted = match draw.below(4)? {
        0 => model.epoch.saturating_sub(1),
        1 => model.epoch.saturating_add(1),
        _ => model.epoch,
    };
    let intent = intent(side.byte, SecurityEpoch::new(admitted));
    let (seen, warrant) = match fence.authorize(effect_key(&intent, 1)?, &intent) {
        Ok(warrant) => (Ok(()), Some((warrant, admitted))),
        Err(refusal) => (Err(refusal), None),
    };
    assert_eq!(
        seen,
        model.verdict(side, admitted),
        "{at}: the mint's verdict"
    );
    side.warrant = warrant;
    Ok(format!("mint {}: {seen:?}", side.byte))
}

/// Presents `side`'s warrant at the handoff and counts it, as a reach does.
fn hand_off(fence: &mut RevocationFence, model: &mut Model, side: &Side, at: &str) -> String {
    let Some((ref warrant, admitted)) = side.warrant else {
        return format!("handoff {}: no warrant", side.byte);
    };
    let intent = intent(side.byte, SecurityEpoch::new(admitted));
    let expected = model.verdict(side, admitted);
    assert_eq!(
        fence.revalidate(warrant, &intent),
        expected,
        "{at}: the handoff's verdict"
    );
    assert_eq!(
        fence.spend(warrant, &intent),
        expected,
        "{at}: the count's verdict"
    );
    if expected.is_ok() {
        model.spent = model.spent.saturating_add(1);
    }
    format!("handoff {}: {expected:?}", side.byte)
}

/// One seeded schedule of mints, handoffs, one tenant's withdrawal, epoch moves
/// and contacts with the source, over one fence and two tenants.
fn racing_withdrawal(seed: u64) -> Outcome<Vec<String>> {
    let mut draw = Seeded::from_seed(seed);
    let bound = u32::try_from(draw.below(6)?)?;
    let mut fence = RevocationFence::new(SecurityEpoch::INITIAL, bound)?;
    let mut model = Model {
        epoch: 0,
        bound,
        spent: 0,
    };
    let mut leaving = Side {
        byte: 1,
        withdrawn: false,
        warrant: None,
    };
    let mut staying = Side {
        byte: 2,
        withdrawn: false,
        warrant: None,
    };
    let mut trace = Vec::new();
    for step in 0..STEPS {
        let side = match draw.below(2)? {
            0 => &mut leaving,
            _ => &mut staying,
        };
        let at = format!("seed {seed} step {step}");
        let line = match draw.below(16)? {
            0..=5 => mint(&fence, &model, side, &mut draw, &at)?,
            6..=11 => hand_off(&mut fence, &mut model, side, &at),
            12 => {
                let first = fence.revoke(operation(leaving.byte))?;
                assert_eq!(first, !leaving.withdrawn, "seed {seed}: one way");
                leaving.withdrawn = true;
                format!("withdraw: {first}")
            }
            13 => {
                model.epoch = model.epoch.saturating_add(1);
                let stood = fence.advance_epoch()?;
                assert_eq!(stood.value(), model.epoch, "seed {seed}: advance");
                format!("advance: {stood}")
            }
            _ => {
                let reported = draw.below(model.epoch.saturating_add(3))?;
                model.epoch = model.epoch.max(reported);
                model.spent = 0;
                let stood = fence.authenticate(SecurityEpoch::new(reported))?;
                assert_eq!(stood.value(), model.epoch, "seed {seed}: never back");
                format!("report {reported}: {stood}")
            }
        };
        assert_eq!(
            fence.offline_spent()?,
            model.spent,
            "seed {seed} step {step}: only a made reach is counted"
        );
        trace.push(line);
    }
    Ok(trace)
}

#[test]
fn sim_a_withdrawal_racing_the_mint_refuses_only_the_withdrawn_tenant() -> Outcome {
    let lines = replayed(racing_withdrawal)?;
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("handoff 1: Err(Revoked")),
        "no schedule withdrew between a mint and its handoff"
    );
    assert!(
        lines.iter().any(|line| line == "handoff 2: Ok(())"),
        "the other tenant never reached its owner"
    );
    assert!(
        !lines.iter().any(|line| line.contains(" 2: Err(Revoked")),
        "one tenant's withdrawal refused the other"
    );
    Ok(())
}

/// Walks a fence into the top of the epoch space with both tenants holding
/// warrants, then closes it with a report past the end.
fn saturated(seed: u64) -> Outcome<Vec<String>> {
    let mut draw = Seeded::from_seed(seed);
    let top = LAST_EPOCH.saturating_sub(1);
    let short = draw.below(4)?;
    let mut fence = RevocationFence::new(SecurityEpoch::new(top.saturating_sub(short)), 4)?;
    for _ in 0..short {
        fence.advance_epoch()?;
    }
    assert_eq!(
        fence.advance_epoch(),
        Err(FenceError::EpochExhausted),
        "seed {seed}: the top never wraps"
    );
    assert_eq!(
        fence.epoch()?.value(),
        top,
        "seed {seed}: a refused advance moves nothing"
    );
    let mut held = Vec::new();
    for tenant in [1_u8, 2] {
        let intent = intent(tenant, SecurityEpoch::new(top));
        let warrant = fence.authorize(effect_key(&intent, 1)?, &intent)?;
        held.push((intent, warrant));
    }
    assert_eq!(
        fence.authenticate(SecurityEpoch::new(LAST_EPOCH)),
        Err(FenceError::EpochExhausted),
        "seed {seed}: the closing report names why"
    );
    let mut trace = vec![format!("closed after {short} advances")];
    let first = usize::try_from(draw.below(2)?)?;
    for pair in held.iter().cycle().skip(first).take(held.len()) {
        let (intent, warrant) = (&pair.0, &pair.1);
        assert_eq!(
            fence.revalidate(warrant, intent),
            Err(FenceRefusal::Closed),
            "seed {seed}: a warrant minted before the close hands off nothing"
        );
        assert_eq!(
            fence.spend(warrant, intent),
            Err(FenceRefusal::Closed),
            "seed {seed}: and counts nothing"
        );
        trace.push(format!("refused {}", intent.tenant()));
    }
    assert_eq!(
        fence.authenticate(SecurityEpoch::new(LAST_EPOCH)),
        Err(FenceError::Closed),
        "seed {seed}: a closed fence says it is closed"
    );
    assert_eq!(
        fence.offline_spent()?,
        0,
        "seed {seed}: nothing was counted"
    );
    Ok(trace)
}

#[test]
fn sim_a_saturated_epoch_closes_the_fence_for_both_tenants() -> Outcome {
    let lines = replayed(saturated)?;
    assert!(
        lines.iter().any(|line| line == "closed after 0 advances")
            && lines.iter().any(|line| line == "closed after 3 advances"),
        "the seeds reach both ends of the walk to the top"
    );
    Ok(())
}
