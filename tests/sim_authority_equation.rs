//! The authority equation through the public contracts surface, against a bitmask model.
//!
//! Source: Cell 04 (child grants = parent grants ∩ resource policy ∩ budget ∩ expiry, validated
//! again at the effect boundary), E30 (expiry never consents), E71 (an epoch only goes up and
//! never wraps), larry#477 and CWE-639 (a caller presenting another principal's record). The
//! oracle is a six-bit mask and plain integers, never the code's own set walk. One seed draws
//! every world; the same seed draws the same world.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use lgwks_larry::contracts::authority::{
    AttenuationRequest, Budget, BudgetUnit, EffectClaim, Grant, MAX_DELEGATION_DEPTH,
    ResourcePolicy, Scope, SecurityEpoch, attenuate, validate_at_effect_boundary,
};
use lgwks_larry::contracts::error::AuthorityError;
use lgwks_larry::contracts::ids::{OperationId, TenantId, WorkerId};
use lgwks_larry::contracts::replay::{
    BudgetSnapshot, CapabilitySnapshot, Decision, DenialReason, EffectRequest, PolicySnapshot,
    ValiditySnapshot, decide,
};
use lgwks_std::json;

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Seeds each simulation draws.
const SEEDS: u64 = 2_000;

/// Each scope beside its mask bit, in declaration order (the order a sorted walk names them).
const TABLE: [(Scope, u8); 6] = [
    (Scope::FileRead, 1),
    (Scope::FileWrite, 2),
    (Scope::NetworkEgress, 4),
    (Scope::ProcessSpawn, 8),
    (Scope::ModelInvoke, 16),
    (Scope::ModelCommand, 32),
];

/// Every unit.
const UNITS: [BudgetUnit; 3] = [
    BudgetUnit::Requests,
    BudgetUnit::Tokens,
    BudgetUnit::MilliCents,
];

/// The seeded stream (splitmix64), written out so a lockfile bump cannot move a replay.
struct Stream(u64);

impl Stream {
    /// The next raw draw.
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut word = self.0;
        word = (word ^ (word >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        word = (word ^ (word >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        word ^ (word >> 31)
    }

    /// A value below `bound`.
    fn below(&mut self, bound: u64) -> Outcome<u64> {
        self.next()
            .checked_rem(bound)
            .ok_or_else(|| "a zero bound".into())
    }

    /// One in `odds` draws is true.
    fn one_in(&mut self, odds: u64) -> Outcome<bool> {
        Ok(self.below(odds)? == 0)
    }

    /// A scope mask, any of the 64.
    fn mask(&mut self) -> Outcome<u8> {
        Ok(u8::try_from(self.below(64)?)?)
    }

    /// A non-empty scope mask.
    fn some_mask(&mut self) -> Outcome<u8> {
        Ok(u8::try_from(self.below(63)?)?.saturating_add(1))
    }

    /// One of `items`.
    fn pick<T: Copy>(&mut self, items: &[T]) -> Outcome<T> {
        let slot = usize::try_from(self.below(u64::try_from(items.len())?)?)?;
        items
            .get(slot)
            .copied()
            .ok_or_else(|| "nothing to pick".into())
    }

    /// A budget limit, edges of the number line included.
    fn limit(&mut self) -> Outcome<u64> {
        Ok(match self.below(8)? {
            0 => 0,
            1 => 1,
            2 => u64::MAX,
            3 => u64::MAX.saturating_sub(1),
            _ => self.below(1_000)?,
        })
    }

    /// Any unit.
    fn unit(&mut self) -> Outcome<BudgetUnit> {
        self.pick(&UNITS)
    }
}

/// The scopes `mask` names.
fn scopes_of(mask: u8) -> BTreeSet<Scope> {
    TABLE
        .iter()
        .filter(|&&(_, bit)| mask & bit != 0)
        .map(|&(scope, _)| scope)
        .collect()
}

/// The lowest scope of `mask`, the one a sorted walk names first.
fn lowest(mask: u8) -> Option<Scope> {
    TABLE
        .iter()
        .find(|&&(_, bit)| mask & bit != 0)
        .map(|&(scope, _)| scope)
}

/// The instant `secs` seconds into the Unix epoch.
fn at(secs: u64) -> Outcome<SystemTime> {
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::new(secs, 0))
        .ok_or_else(|| "this platform cannot place the instant".into())
}

/// A tenant named by one byte.
fn tenant(byte: u8) -> Outcome<TenantId> {
    Ok(TenantId::from_bytes([byte; 16])?)
}

/// A worker named by one byte.
fn worker(byte: u8) -> Outcome<WorkerId> {
    Ok(WorkerId::from_bytes([byte; 16])?)
}

/// What a fool asks of one attenuation, drawn from a seed.
struct Ask {
    /// Scopes the parent holds.
    parent_mask: u8,
    /// Scopes the current policy allows.
    policy_mask: u8,
    /// Scopes the child is asked to hold.
    request_mask: u8,
    /// The parent's depth.
    depth: u8,
    /// The parent's purse.
    parent_budget: Budget,
    /// The child's requested purse.
    request_budget: Budget,
    /// The parent's lease end, in seconds.
    parent_expiry: u64,
    /// The child's requested lease end, in seconds.
    request_expiry: u64,
}

impl Ask {
    /// A world drawn from `stream`.
    fn draw(stream: &mut Stream) -> Outcome<Self> {
        let parent_unit = stream.unit()?;
        let request_unit = if stream.one_in(3)? {
            stream.unit()?
        } else {
            parent_unit
        };
        Ok(Self {
            parent_mask: stream.mask()?,
            policy_mask: stream.mask()?,
            request_mask: stream.mask()?,
            depth: u8::try_from(stream.below(4)?)?,
            parent_budget: Budget::new(stream.limit()?, parent_unit),
            request_budget: Budget::new(stream.limit()?, request_unit),
            parent_expiry: stream.below(1 << 34)?.saturating_add(1_000),
            request_expiry: stream.below(1 << 34)?.saturating_add(1_000),
        })
    }

    /// The scopes that survive the intersection.
    fn surviving(&self) -> u8 {
        self.request_mask & self.parent_mask & self.policy_mask
    }

    /// Every refusal that would be right for this ask.
    fn applicable(&self) -> Vec<AuthorityError> {
        let mut found = Vec::new();
        if self.depth.saturating_add(1) > MAX_DELEGATION_DEPTH {
            found.push(AuthorityError::DelegationDepthExceeded {
                depth: self.depth.saturating_add(1),
                max: MAX_DELEGATION_DEPTH,
            });
        }
        if self.surviving() == 0 {
            found.push(AuthorityError::EmptyAttenuation);
        }
        if self.request_budget.unit() != self.parent_budget.unit() {
            found.push(AuthorityError::BudgetUnitMismatch {
                parent: self.parent_budget.unit(),
                requested: self.request_budget.unit(),
            });
        }
        found
    }

    /// The child this ask must produce is the intersection, field by field.
    fn assert_child_is_the_intersection(&self, seed: u64, child: &Grant) -> Outcome {
        assert_eq!(
            child.scopes(),
            &scopes_of(self.surviving()),
            "seed {seed}: scopes"
        );
        assert_eq!(
            child.budget(),
            Budget::new(
                self.request_budget.limit().min(self.parent_budget.limit()),
                self.parent_budget.unit()
            ),
            "seed {seed}: the purse is the smaller one"
        );
        assert_eq!(
            child.expiry(),
            at(self.request_expiry.min(self.parent_expiry))?,
            "seed {seed}: the lease is the earlier one"
        );
        assert_eq!(
            child.delegation_depth(),
            self.depth.saturating_add(1),
            "seed {seed}: one hop deeper"
        );
        let again: Grant = json::from_str(&json::to_string(child)?)?;
        assert_eq!(&again, child, "seed {seed}: the child survives a decode");
        Ok(())
    }
}

/// A fool hands a child more than the parent holds: a scope the parent lacks, a policy that has
/// since shrunk, a bigger purse, a later expiry, a unit swap, a fourth hop. Whatever the fool
/// asks, the child is the intersection or a refusal, and no authority ever grows down a chain.
#[test]
fn sim_a_child_grant_is_the_intersection_and_authority_never_grows_down_a_chain() -> Outcome {
    let (mut minted, mut judged) = (0_u64, 0_u64);
    for seed in 0..SEEDS {
        let mut stream = Stream(seed);
        let ask = Ask::draw(&mut stream)?;
        let owner = tenant(u8::try_from(stream.below(200)?)?.saturating_add(1))?;
        let (parent_holder, child_holder) = (worker(2)?, worker(3)?);
        let parent = Grant::new(
            owner,
            parent_holder,
            scopes_of(ask.parent_mask),
            ask.parent_budget,
            at(ask.parent_expiry)?,
            ask.depth,
        )?;
        let request = AttenuationRequest::new(
            child_holder,
            scopes_of(ask.request_mask),
            ask.request_budget,
            at(ask.request_expiry)?,
        );
        let policy = ResourcePolicy::new(scopes_of(ask.policy_mask));
        let applicable = ask.applicable();
        let child = match attenuate(&parent, &policy, &request) {
            Ok(child) => child,
            Err(refusal) => {
                assert!(
                    applicable.contains(&refusal),
                    "seed {seed}: refused for {refusal:?}, but only {applicable:?} apply"
                );
                continue;
            }
        };
        assert!(
            applicable.is_empty(),
            "seed {seed}: minted a child though {applicable:?} apply"
        );
        assert_eq!(child.tenant(), owner, "seed {seed}: tenant is inherited");
        assert_eq!(child.holder(), child_holder, "seed {seed}: holder is asked");
        ask.assert_child_is_the_intersection(seed, &child)?;
        minted = minted.saturating_add(1);

        // Monotone: whatever the child may do at the boundary, its parent may do too.
        for _ in 0..4 {
            let claim_mask = if stream.one_in(2)? {
                ask.surviving() & stream.mask()?
            } else {
                stream.mask()?
            };
            let claim_scopes = scopes_of(claim_mask);
            let bound = ask.parent_budget.limit().saturating_add(2);
            let cost = Budget::new(stream.below(bound)?, ask.parent_budget.unit());
            let now = at(stream.below(ask.parent_expiry.saturating_add(10))?)?;
            let by_child = EffectClaim::new(owner, child_holder, &claim_scopes, cost);
            let by_parent = EffectClaim::new(owner, parent_holder, &claim_scopes, cost);
            if validate_at_effect_boundary(&child, &by_child, &policy, now).is_ok() {
                judged = judged.saturating_add(1);
                assert_eq!(
                    validate_at_effect_boundary(&parent, &by_parent, &policy, now),
                    Ok(()),
                    "seed {seed}: the child did what its parent cannot"
                );
                assert_eq!(
                    claim_mask & !(ask.parent_mask & ask.policy_mask),
                    0,
                    "seed {seed}: the child used a scope outside parent and policy"
                );
            }
        }
    }
    assert!(minted >= 100, "the drive minted only {minted} children");
    assert!(
        judged >= 20,
        "the drive admitted only {judged} child claims"
    );
    Ok(())
}

/// What a claim at the boundary is, drawn from a seed.
struct Boundary {
    /// Scopes the grant holds.
    grant_mask: u8,
    /// Scopes the current policy allows.
    policy_mask: u8,
    /// Scopes the claim requires.
    claim_mask: u8,
    /// The grant's purse.
    purse: Budget,
    /// The claim's cost.
    cost: Budget,
    /// The lease end, in seconds.
    expiry: u64,
    /// The instant the authority layer reports.
    now: SystemTime,
    /// The tenant the claim names.
    claim_tenant: TenantId,
    /// The worker presenting.
    claim_holder: WorkerId,
}

impl Boundary {
    /// A claim drawn from `stream` against the grant held by tenant 7 and worker 4.
    fn draw(stream: &mut Stream) -> Outcome<Self> {
        let purse = Budget::new(stream.limit()?, stream.unit()?);
        let cost_unit = if stream.one_in(5)? {
            stream.unit()?
        } else {
            purse.unit()
        };
        let cost = if stream.one_in(3)? {
            purse.limit().saturating_add(stream.below(3)?)
        } else {
            stream.below(purse.limit().saturating_add(1))?
        };
        let expiry = stream.below(1 << 34)?.saturating_add(10);
        let end = at(expiry)?;
        let now = match stream.below(6)? {
            0 => end,
            1 => end
                .checked_sub(Duration::from_nanos(1))
                .ok_or("before epoch")?,
            2 => end
                .checked_add(Duration::from_nanos(1))
                .ok_or("after the end of time")?,
            3 => SystemTime::UNIX_EPOCH,
            4 => at(expiry.saturating_add(1_000_000))?,
            _ => at(expiry.saturating_sub(5))?,
        };
        let (grant_mask, policy_mask) = (stream.mask()?, stream.mask()?);
        let claim_mask = if stream.one_in(2)? {
            grant_mask & policy_mask & stream.mask()?
        } else {
            stream.mask()?
        };
        Ok(Self {
            grant_mask,
            policy_mask,
            claim_mask,
            purse,
            cost: Budget::new(cost, cost_unit),
            expiry,
            now,
            claim_tenant: tenant(if stream.one_in(6)? { 8 } else { 7 })?,
            claim_holder: worker(if stream.one_in(6)? { 5 } else { 4 })?,
        })
    }

    /// The refusal the documented order names first, or none.
    fn expected(&self) -> Outcome<Result<(), AuthorityError>> {
        let (own, holder) = (tenant(7)?, worker(4)?);
        let end = at(self.expiry)?;
        let refusal = if self.claim_tenant != own {
            Some(AuthorityError::ForeignTenant {
                grant: own,
                effect: self.claim_tenant,
            })
        } else if self.claim_holder != holder {
            Some(AuthorityError::ForeignHolder {
                holder,
                presenter: self.claim_holder,
            })
        } else if self.now >= end {
            Some(AuthorityError::GrantExpired {
                expiry: end,
                now: self.now,
            })
        } else if let Some(scope) = lowest(self.claim_mask & !self.grant_mask) {
            Some(AuthorityError::ScopeNotGranted { scope })
        } else if self.cost.unit() != self.purse.unit() {
            Some(AuthorityError::BudgetUnitMismatch {
                parent: self.purse.unit(),
                requested: self.cost.unit(),
            })
        } else if self.cost.limit() > self.purse.limit() {
            Some(AuthorityError::BudgetExhausted {
                required: self.cost.limit(),
                available: self.purse.limit(),
                unit: self.purse.unit(),
            })
        } else {
            lowest(self.claim_mask & !self.policy_mask)
                .map(|scope| AuthorityError::ScopeOutsidePolicy { scope })
        };
        match refusal {
            Some(error) => Ok(Err(error)),
            None => Ok(Ok(())),
        }
    }
}

/// A confused deputy presents the wrong tenant, the wrong worker, a stale clock, a scope never
/// granted, the wrong unit, too much cost and a policy that moved: the boundary names exactly
/// the first of them, in the documented order, and an instant at the expiry is already expired.
#[test]
fn sim_the_boundary_names_the_first_refusal_in_the_documented_order() -> Outcome {
    let mut admitted = 0_u64;
    for seed in 0..SEEDS {
        let mut stream = Stream(seed ^ 0xA5A5);
        let case = Boundary::draw(&mut stream)?;
        let grant = Grant::new(
            tenant(7)?,
            worker(4)?,
            scopes_of(case.grant_mask),
            case.purse,
            at(case.expiry)?,
            0,
        )?;
        let claim_scopes = scopes_of(case.claim_mask);
        let claim = EffectClaim::new(
            case.claim_tenant,
            case.claim_holder,
            &claim_scopes,
            case.cost,
        );
        let policy = ResourcePolicy::new(scopes_of(case.policy_mask));
        let expected = case.expected()?;
        assert_eq!(
            validate_at_effect_boundary(&grant, &claim, &policy, case.now),
            expected,
            "seed {seed}"
        );
        admitted = admitted.saturating_add(u64::from(expected.is_ok()));
        // The grant alone never sees the policy, so it answers the same but for that one refusal.
        let alone = match expected {
            Err(AuthorityError::ScopeOutsidePolicy { .. }) => Ok(()),
            other => other,
        };
        assert_eq!(
            grant.covers(&claim, case.now),
            alone,
            "seed {seed}: covers is the boundary minus the policy"
        );
    }
    assert!(admitted >= 40, "the drive admitted only {admitted} claims");
    Ok(())
}

/// An agent replays an epoch snapshot from last month, a restore resets a counter, a drained
/// counter sits at the top of the number line: the type has no way back and no wrap, orders as
/// the number does, hashes as it compares and reads as "epoch N".
#[test]
fn sim_a_security_epoch_orders_as_its_number_and_has_no_way_back_and_no_wrap() -> Outcome {
    let edges = [0, 1, 2, u64::MAX - 2, u64::MAX - 1, u64::MAX];
    for seed in 0..SEEDS {
        let mut stream = Stream(seed ^ 0xE71);
        let first = if stream.one_in(3)? {
            stream.pick(&edges)?
        } else {
            stream.next()
        };
        let second = if stream.one_in(3)? {
            stream.pick(&edges)?
        } else {
            stream.next()
        };
        let (left, right) = (SecurityEpoch::new(first), SecurityEpoch::new(second));
        assert_eq!(left.cmp(&right), first.cmp(&second), "seed {seed}: order");
        assert_eq!(
            left.partial_cmp(&right),
            first.partial_cmp(&second),
            "seed {seed}: partial order"
        );
        assert_eq!(left == right, first == second, "seed {seed}: equality");
        assert_eq!(left.value(), first, "seed {seed}: value");
        assert_eq!(
            format!("{left}"),
            format!("epoch {first}"),
            "seed {seed}: display"
        );
        let held: BTreeSet<SecurityEpoch> = [left, right].into_iter().collect();
        assert_eq!(
            held.len(),
            if first == second { 1 } else { 2 },
            "seed {seed}: identity"
        );
        let again: SecurityEpoch = json::from_str(&json::to_string(&left)?)?;
        assert_eq!(
            again, left,
            "seed {seed}: a stored epoch reads back as itself"
        );
        match left.successor() {
            Some(next) => {
                assert_ne!(
                    first,
                    u64::MAX,
                    "seed {seed}: the last epoch has no successor"
                );
                assert_eq!(Some(next.value()), first.checked_add(1), "seed {seed}");
                assert!(next > left && left < next, "seed {seed}: it only goes up");
            }
            None => assert_eq!(first, u64::MAX, "seed {seed}: only the last epoch has none"),
        }
    }
    // Walk off the end: exactly `back` steps from `MAX - back`, then None for good, never a wrap.
    for back in 0..6_u64 {
        let mut epoch = SecurityEpoch::new(u64::MAX - back);
        let mut steps = 0_u64;
        while let Some(next) = epoch.successor() {
            assert!(next > epoch, "{back} back: a step goes up");
            epoch = next;
            steps = steps.saturating_add(1);
        }
        assert_eq!(steps, back, "{back} steps reach the last epoch");
        assert_eq!(epoch.value(), u64::MAX, "{back} back: it stops at the top");
        assert_eq!(epoch.successor(), None, "asking again never wraps either");
    }
    Ok(())
}

/// One request to the reducer, as masks.
struct Case {
    /// Scopes the effect requires.
    required: u8,
    /// Scopes the policy allows.
    allowed: u8,
    /// Scopes the worker is capable of.
    capable: u8,
}

impl Case {
    /// What the reducer must say while the lease and the purse are fine.
    fn expected(&self) -> Decision {
        if let Some(scope) = lowest(self.required & !self.allowed) {
            return Decision::Denied {
                reason: DenialReason::PolicyRefuses { scope },
            };
        }
        if let Some(scope) = lowest(self.required & !self.capable) {
            return Decision::Denied {
                reason: DenialReason::CapabilityMissing { scope },
            };
        }
        Decision::Authorized
    }

    /// The reducer's answer for a lease observed at `observed` and ending at `until`.
    fn decided(&self, observed: u64, until: u64, skew: Duration) -> Outcome<Decision> {
        let request = EffectRequest::new(
            OperationId::from_bytes([9; 16])?,
            scopes_of(self.required),
            1,
            BudgetUnit::Requests,
            at(observed)?,
        )?;
        Ok(decide(
            &request,
            &PolicySnapshot::new(1, scopes_of(self.allowed)),
            &BudgetSnapshot::new(5, BudgetUnit::Requests),
            &CapabilitySnapshot::new(scopes_of(self.capable)),
            &ValiditySnapshot::with_skew(at(until)?, skew),
        ))
    }
}

/// One thread's walk over every policy and capability pair, in its own seeded order.
fn walk_every_pair(thread: u64) -> Result<usize, String> {
    let text = |error: Box<dyn std::error::Error>| error.to_string();
    let mut order: Vec<(u8, u8)> = Vec::new();
    for allowed in 0..64_u8 {
        for capable in 0..64_u8 {
            order.push((allowed, capable));
        }
    }
    let mut stream = Stream(0xCAFE_u64.saturating_add(thread));
    let mut index = order.len();
    while index > 1 {
        index = index.saturating_sub(1);
        let bound = u64::try_from(index.saturating_add(1)).map_err(|error| error.to_string())?;
        let pick = usize::try_from(stream.below(bound).map_err(text)?)
            .map_err(|error| error.to_string())?;
        order.swap(index, pick);
    }
    let mut judged = 0_usize;
    for &(allowed, capable) in &order {
        let required = stream.some_mask().map_err(text)?;
        let case = Case {
            required,
            allowed,
            capable,
        };
        let got = case.decided(100, 1_000_000, Duration::ZERO).map_err(text)?;
        if got != case.expected() {
            return Err(format!(
                "thread {thread}: required {required:06b} allowed {allowed:06b} capable \
                 {capable:06b} gave {got:?}, wanted {:?}",
                case.expected()
            ));
        }
        judged = judged.saturating_add(1);
    }
    Ok(judged)
}

/// A hundred tenants and eight threads hit the process-wide grant-set cache cold, in eight
/// different orders, over every one of the 64 x 64 policy and capability pairs: a set built for
/// one caller is read by the next, and no caller ever sees another's answer.
#[test]
fn sim_the_shared_grant_set_cache_answers_every_pair_as_the_model_does_under_races() {
    let results: Vec<Result<usize, String>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for thread in 0..8_u64 {
            handles.push(scope.spawn(move || walk_every_pair(thread)));
        }
        let mut joined = Vec::new();
        for handle in handles {
            joined.push(match handle.join() {
                Ok(result) => result,
                Err(_) => Err("a thread panicked".to_owned()),
            });
        }
        joined
    });
    for result in results {
        assert_eq!(result, Ok(4_096), "every pair judged as the model says");
    }
}

/// The clock lies in both directions: a dead battery says 1970, a restore says next year, a
/// lease ends on the very instant it is asked, a deployment allows skew. The lease is exclusive
/// at its end, and more allowed skew never turns a held lease into an expired one. Expiry
/// outranks every other refusal.
#[test]
fn sim_a_lease_is_exclusive_at_its_end_and_more_skew_never_revokes_a_held_lease() -> Outcome {
    let expired = Decision::Denied {
        reason: DenialReason::AuthorityExpired,
    };
    for seed in 0..SEEDS {
        let mut stream = Stream(seed ^ 0x5EED);
        let until = stream.below(1 << 33)?.saturating_add(10);
        let observed = match stream.below(5)? {
            0 => until,
            1 => until.saturating_sub(1),
            2 => until.saturating_add(1),
            3 => 0,
            _ => stream.below(1 << 34)?,
        };
        let case = Case {
            required: stream.some_mask()?,
            allowed: stream.mask()?,
            capable: stream.mask()?,
        };
        let got = case.decided(observed, until, Duration::ZERO)?;
        if observed >= until {
            assert_eq!(
                got, expired,
                "seed {seed}: {observed} is not before {until}"
            );
        } else {
            assert_eq!(
                got,
                case.expected(),
                "seed {seed}: a live lease judges scopes"
            );
        }
        let open = Case {
            required: case.required,
            allowed: 63,
            capable: 63,
        };
        let mut was_held = open.decided(observed, until, Duration::ZERO)? != expired;
        for skew in [1_u64, 5, 60, 3_600, 1 << 20] {
            let held = open.decided(observed, until, Duration::from_secs(skew))? != expired;
            assert!(
                held || !was_held,
                "seed {seed}: allowing {skew}s of skew expired a lease that held without it"
            );
            was_held = held;
        }
    }
    Ok(())
}
