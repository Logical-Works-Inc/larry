//! The atomic-compare-and-dispatch owner double shared by the display and
//! protocol ingress falsifiers. Nothing here reaches a network; the owner
//! models an atomic effect boundary over deterministic seeded identity.

use std::time::{Duration, SystemTime};

use super::admitted::admitted;
use lgwks_larry::contracts::authority::SecurityEpoch;
use lgwks_larry::contracts::binding::{
    BindingError, BindingField, EffectTarget, PayloadHasher, ResolvedEffect,
};
use lgwks_larry::contracts::effect::{EffectIntent, EffectOutcome};
use lgwks_larry::contracts::ids::{OperationId, TenantId, WorkerId};
use lgwks_larry::runtime::owner::{EffectOwner, validate_proof};
use lgwks_runtime::kernel::cap::{Auth, Cap};
use lgwks_runtime::kernel::gate::GrantSet;

/// Host-authenticated holder the display journeys share: the identity every
/// grant names, without sharing the grants themselves across tenants.
#[must_use]
pub(crate) fn holder() -> WorkerId {
    admitted(WorkerId::from_bytes, [42; 16])
}

/// Seed-selected field with a separate oracle from the digest implementation.
#[must_use]
pub(crate) fn swapped_field(seed: u64) -> BindingField {
    match seed & 7 {
        0 => BindingField::Resource,
        1 => BindingField::Symlink,
        2 => BindingField::Recipient,
        3 => BindingField::Account,
        4 => BindingField::Payload,
        5 => BindingField::Adapter,
        6 => BindingField::Schema,
        _ => BindingField::PolicyEpoch,
    }
}

/// Opaque fixture identities vary by seed; exactly one field changes.
pub(crate) fn resolved(seed: u64, changed: bool) -> Result<ResolvedEffect, BindingError> {
    let original = seed.to_be_bytes();
    let replacement = seed.saturating_add(1).to_be_bytes();
    let field = seed & 7;
    let bytes = |index| {
        if changed && field == index {
            replacement.as_slice()
        } else {
            original.as_slice()
        }
    };
    let payload = PayloadHasher::start().chunk(bytes(4))?.finish();
    let target = EffectTarget::new(bytes(0), bytes(1), bytes(2), bytes(3), payload, bytes(5))?;
    Ok(ResolvedEffect::new(
        target,
        if changed && field == 6 { 2 } else { 1 },
        SecurityEpoch::new(u64::from(changed && field == 7)),
    ))
}

/// A payload far past the identity-field bound, read in pieces so the binding
/// never takes the whole of it at once (larry#481).
#[derive(Debug, Clone)]
pub(crate) struct LargePayload {
    /// The bytes the effect would send.
    pub(crate) bytes: Vec<u8>,
    /// Bytes of one read.
    pub(crate) piece: usize,
    /// The byte that differs from the swap observation on.
    pub(crate) changed_at: usize,
}

impl LargePayload {
    /// The identity of the payload as it stands, streamed one piece at a time.
    fn resolved(&self) -> Result<ResolvedEffect, BindingError> {
        let mut hasher = PayloadHasher::start();
        for piece in self.bytes.chunks(self.piece.max(1)) {
            hasher = hasher.chunk(piece)?;
        }
        let target = EffectTarget::new(b"large", b"", b"", b"", hasher.finish(), b"large")?;
        Ok(ResolvedEffect::new(target, 1, SecurityEpoch::INITIAL))
    }
}

/// A deterministic owner whose fourth observation is the atomic effect boundary.
#[derive(Debug, Clone)]
pub(crate) struct AtomicOwner {
    /// Single seed controls bytes, identity, time and fault location.
    pub(crate) seed: u64,
    /// Observation number that swaps one field; zero never swaps.
    pub(crate) change_on: u64,
    /// Observations already made.
    pub(crate) observations: u64,
    /// Whether the effect's response is deliberately lost.
    pub(crate) lose_reply: bool,
    /// The large payload this owner binds instead of its seeded fields.
    pub(crate) large: Option<LargePayload>,
    /// Bounded by the runtime queue/workload in these tests; read through `executed`.
    executed: Vec<(TenantId, OperationId, ResolvedEffect)>,
}

impl AtomicOwner {
    /// Starts an isolated owner without an ambient clock or network.
    #[must_use]
    pub(crate) fn new(seed: u64, change_on: u64) -> Self {
        Self {
            seed,
            change_on,
            observations: 0,
            lose_reply: false,
            large: None,
            executed: Vec::new(),
        }
    }

    /// Every bound effect this owner executed, in dispatch order: tenant, operation, target.
    #[must_use]
    pub(crate) fn executed(&self) -> &[(TenantId, OperationId, ResolvedEffect)] {
        &self.executed
    }

    /// Atomically observes the same scripted state used by execution.
    fn observe(&mut self) -> Result<ResolvedEffect, BindingError> {
        self.observations = self.observations.saturating_add(1);
        if let Some(large) = self.large.as_mut() {
            if self.observations == self.change_on
                && let Some(byte) = large.bytes.get_mut(large.changed_at)
            {
                *byte ^= 1;
            }
            return large.resolved();
        }
        resolved(
            self.seed,
            self.change_on != 0 && self.observations >= self.change_on,
        )
    }
}

impl EffectOwner for AtomicOwner {
    fn resolve(&mut self, _intent: &EffectIntent) -> Result<Option<ResolvedEffect>, BindingError> {
        self.observe().map(Some)
    }

    fn dispatch_bound(
        &mut self,
        bound: &EffectIntent,
        credential: &Auth,
        required: &[Cap],
        _observed_at: SystemTime,
    ) -> Result<EffectOutcome, BindingError> {
        validate_proof(credential, required)?;
        let current = self.observe()?;
        bound
            .binding()
            .ok_or(BindingError::MissingDisplay)?
            .resolved()
            .verify(&current)?;
        // The validated resolved value itself is executed, never a second lookup.
        self.executed
            .push((bound.tenant(), bound.operation(), current));
        Ok(if self.lose_reply {
            EffectOutcome::Unknown {
                operation: bound.operation(),
            }
        } else {
            EffectOutcome::Succeeded {
                operation: bound.operation(),
            }
        })
    }

    fn dispatch(
        &mut self,
        legacy: &EffectIntent,
        credential: &Auth,
        required: &[Cap],
        _observed_at: SystemTime,
    ) -> Result<EffectOutcome, BindingError> {
        // Any legacy dispatch is an observable test failure, not a fallback.
        self.observations = u64::MAX;
        validate_proof(credential, required)?;
        Ok(EffectOutcome::Unknown {
            operation: legacy.operation(),
        })
    }

    fn reconcile(&mut self, intent: &EffectIntent, _at: SystemTime) -> EffectOutcome {
        EffectOutcome::Succeeded {
            operation: intent.operation(),
        }
    }

    /// The boundary is keyed by operation id for good, so a resend of a lost
    /// reply is the binding's to refuse, not the retry rule's (larry#197).
    fn deduplication_window(&self, _intent: &EffectIntent) -> Option<Duration> {
        Some(Duration::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::{AtomicOwner, GrantSet, admitted, holder, resolved, swapped_field};
    use lgwks_larry::contracts::authority::{BudgetUnit, Scope, SecurityEpoch};
    use lgwks_larry::contracts::binding::BindingError;
    use lgwks_larry::contracts::effect::ReconciliationStrategy;
    use lgwks_larry::contracts::ids::{OperationId, RunId, TenantId, WorkerId};
    use lgwks_larry::runtime::owner::EffectOwner;
    use lgwks_larry::runtime::payload::WorkProposal;
    use std::time::{Duration, SystemTime};

    /// The atomic fixtures build what they name: a holder, a field oracle, a
    /// stable resolved target and an owner that refuses an unbound dispatch.
    #[test]
    fn atomic_owner_fixtures_build_what_they_name() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(holder(), admitted(WorkerId::from_bytes, [42; 16]));
        assert_ne!(
            swapped_field(0),
            swapped_field(1),
            "different seeds name different fields"
        );
        let kept = resolved(5, false)?;
        assert_eq!(resolved(5, false)?, kept, "one seed resolves identically");
        assert_ne!(
            resolved(5, true)?,
            kept,
            "the swap changes the resolved identity"
        );
        let operation = admitted(OperationId::from_bytes, [1; 16]);
        let body = WorkProposal::new(
            admitted(RunId::from_bytes, [1; 16]),
            admitted(TenantId::from_bytes, [1; 16]),
            operation,
            [Scope::FileRead].into_iter().collect(),
            1,
            BudgetUnit::Requests,
            ReconciliationStrategy::Queryable,
        );
        let intent = body.intent(
            admitted(TenantId::from_bytes, [1; 16]),
            SecurityEpoch::INITIAL,
        );
        let mut owner = AtomicOwner::new(5, 0);
        let proof = GrantSet::empty().issue(&[])?;
        let at = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(1_700_000_000))
            .ok_or("fixture instant overflow")?;
        assert!(
            owner.resolve(&intent)?.is_some(),
            "the atomic owner resolves its target"
        );
        assert!(
            matches!(
                owner.dispatch_bound(&intent, &proof, &[], at),
                Err(BindingError::MissingDisplay)
            ),
            "an unbound intent is refused, never dispatched"
        );
        assert!(owner.executed().is_empty(), "nothing was executed");
        let mut large = AtomicOwner::new(5, 2);
        large.large = Some(super::LargePayload {
            bytes: vec![0; 3],
            piece: 2,
            changed_at: 1,
        });
        let shown = large.resolve(&intent)?;
        assert_ne!(
            large.resolve(&intent)?,
            shown,
            "the second observation sees the changed byte"
        );
        assert_eq!(
            owner.deduplication_window(&intent),
            Some(Duration::MAX),
            "the boundary deduplicates by operation id for good"
        );
        Ok(())
    }
}
