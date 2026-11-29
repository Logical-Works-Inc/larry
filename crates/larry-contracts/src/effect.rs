//! Effect intents, outcomes, reconciliation strategies and immutable
//! terminal receipts (spec Cell 04 effect protocol, R72, D36; work
//! package C02).
//!
//! The effect protocol is: validate/authorize -> reserve budget and write
//! intent -> dispatch with a stable operation ID -> observe/reconcile ->
//! persist outcome -> verify -> integrate/finalize. This module carries the
//! typed records for that protocol; dispatch, persistence and observation
//! belong to later work packages and Logical-DB, not here.
//!
//! R72 invariants encoded:
//!
//! - One unified metadata field — [`ReconciliationStrategy`] — declares
//!   for every effect how its outcome is reconciled:
//!   `Queryable`, `IdempotentRetrySafe`, `RequiresHuman`,
//!   `AlwaysCompensate`.
//! - **`OutcomeUnknown` is a declared terminal disposition, never an
//!   implicit retry.** [`terminal_disposition`] maps an unknown outcome to
//!   a terminal receipt only when the declared strategy makes the unknown
//!   permanent (`RequiresHuman`, `AlwaysCompensate`); for queryable and
//!   idempotent-retry-safe effects an unknown outcome is *not yet*
//!   terminal — it must be resolved by status query or a bounded,
//!   declared retry, never by blind resend (E56). Compensation under
//!   `AlwaysCompensate` is a new authorized effect, not time travel.
//! - **Terminal receipts are immutable once constructed.** The receipt
//!   exposes no mutation API; later evidence appends a
//!   [`SupersedingResolution`] that references the original receipt's
//!   digest (Cell 04: superseding resolution, not an in-place rewrite).

use crate::authority::SecurityEpoch;
#[cfg(feature = "serde")]
use crate::decode::{DecodeError, same_digest};
use crate::ids::{ContentDigest, DigestFormat, DigestKind, EffectId, OperationId, RunId, TenantId};

#[cfg(feature = "serde")]
use lgwks_std::json::serde::{Deserialize, Serialize};

/// Maximum dispatch attempts for an eligible effect (Cell 05: retry <= 3).
pub const MAX_EFFECT_ATTEMPTS: u8 = 3;

/// How an effect's outcome is reconciled (R72, D36 unified metadata).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(crate = "lgwks_std::json::serde"))]
#[non_exhaustive]
pub enum ReconciliationStrategy {
    /// The endpoint supports status queries: resolve unknowns by querying.
    Queryable,
    /// The endpoint accepts idempotent retries under the stable operation
    /// ID: retries are bounded and declared, never blind.
    IdempotentRetrySafe,
    /// No query, no idempotency: an unknown outcome is permanent and
    /// requires a human decision.
    RequiresHuman,
    /// No query, no idempotency: an unknown outcome is permanent and is
    /// discharged through a new authorized compensation effect.
    AlwaysCompensate,
}

impl ReconciliationStrategy {
    /// The declared reconciliation action for this strategy, with `max_attempts`
    /// as the retry bound the runtime's settings declare (default
    /// [`MAX_EFFECT_ATTEMPTS`], larry#212).
    ///
    /// `RequiresHuman` and `AlwaysCompensate` never retry: an unknown
    /// outcome for them is permanent, and retry eligibility is impossible
    /// for non-idempotent effects whose outcome is unknown (Cell 04, E56).
    #[must_use]
    pub const fn reconciliation_action(self, max_attempts: u8) -> ReconciliationAction {
        match self {
            Self::Queryable => ReconciliationAction::Observe,
            Self::IdempotentRetrySafe => ReconciliationAction::RetryBounded { max_attempts },
            Self::RequiresHuman | Self::AlwaysCompensate => ReconciliationAction::LeaveUnknown,
        }
    }

    /// Whether an unknown outcome under this strategy is a declared
    /// permanent disposition (R72: OutcomeUnknown can be permanent).
    #[must_use]
    pub const fn unknown_outcome_is_permanent(self) -> bool {
        matches!(self, Self::RequiresHuman | Self::AlwaysCompensate)
    }
}

/// The non-temporal recovery action derived from a reconciliation strategy.
///
/// `lgwks_std::retry::RetryPolicy` owns attempt timing, backoff, deadline and
/// jitter. This enum deliberately owns no schedule: it selects an idempotent
/// re-dispatch, an observation, or a permanent unknown disposition. A future
/// owner adapter composes its chosen `lgwks_std` retry budget only for the
/// [`Self::RetryBounded`] action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum ReconciliationAction {
    /// No owner reach is authorized; retain the ambiguous outcome.
    LeaveUnknown,
    /// At most `max_attempts` dispatches, reusing the stable operation ID.
    RetryBounded {
        /// The inclusive attempt ceiling (Cell 05 default: 3).
        max_attempts: u8,
    },
    /// Re-dispatch is replaced by a status query until the endpoint resolves.
    Observe,
}

/// What an [`EffectIntent`] holds, in memory and on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(crate = "lgwks_std::json::serde"))]
struct EffectIntentFields {
    /// The local effect record identity.
    id: EffectId,
    /// Operation ID presented to the external endpoint.
    operation: OperationId,
    /// Run that reserved the effect.
    run: RunId,
    /// Tenant owning the effect.
    tenant: TenantId,
    /// Declared reconciliation metadata (R72).
    strategy: ReconciliationStrategy,
    /// Authority generation of the reservation.
    admission_epoch: SecurityEpoch,
    /// Exact displayed target; absent only for effect-free lifecycle fixtures.
    #[cfg_attr(feature = "serde", serde(default))]
    binding: Option<crate::binding::EffectBinding>,
}

/// A reserved, recorded intent to perform one external effect.
///
/// Written before dispatch (Cell 04: reserve budget and write intent) so
/// that a crash after reservation leaves durable evidence that the effect
/// may have happened — which is exactly why an ambiguous crash can never
/// be treated as "did not happen".
///
/// The intent is also the *recovery contract* D48 requires to be persisted
/// before dispatch: [`EffectIntent::admission_epoch`] records the authority
/// generation the reservation was admitted under, which is what a restored
/// runtime needs in order to know whether that reservation still stands.
/// The epoch is supplied by the runtime's dispatch fence, never by the
/// proposal being admitted — a command cannot declare the security facts of
/// its own admission (D42, E63).
///
/// A holder reads every field and writes none, so an intent cannot be moved to
/// another tenant or authority generation after it is built (CWE-471, larry#483).
///
/// ```
/// # use larry_contracts::authority::SecurityEpoch;
/// # use larry_contracts::effect::{EffectIntent, ReconciliationStrategy};
/// # use larry_contracts::ids::{EffectId, OperationId, RunId, TenantId};
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let intent = EffectIntent::new(
/// #     EffectId::from_bytes([1; 16])?,
/// #     OperationId::from_bytes([2; 16])?,
/// #     RunId::from_bytes([3; 16])?,
/// #     TenantId::from_bytes([4; 16])?,
/// #     ReconciliationStrategy::Queryable,
/// #     SecurityEpoch::INITIAL,
/// # );
/// let mut held = intent;
/// assert_eq!(held.tenant(), TenantId::from_bytes([4; 16])?);
/// # Ok(())
/// # }
/// ```
///
/// ```compile_fail
/// # use larry_contracts::authority::SecurityEpoch;
/// # use larry_contracts::effect::{EffectIntent, ReconciliationStrategy};
/// # use larry_contracts::ids::{EffectId, OperationId, RunId, TenantId};
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let intent = EffectIntent::new(
/// #     EffectId::from_bytes([1; 16])?,
/// #     OperationId::from_bytes([2; 16])?,
/// #     RunId::from_bytes([3; 16])?,
/// #     TenantId::from_bytes([4; 16])?,
/// #     ReconciliationStrategy::Queryable,
/// #     SecurityEpoch::INITIAL,
/// # );
/// let mut held = intent;
/// held.tenant = TenantId::from_bytes([5; 16])?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(crate = "lgwks_std::json::serde"))]
#[cfg_attr(feature = "serde", serde(from = "EffectIntentFields"))]
pub struct EffectIntent(EffectIntentFields);

/// A decode builds the intent through the constructor, as every other holder does.
#[cfg(feature = "serde")]
impl From<EffectIntentFields> for EffectIntent {
    fn from(stored: EffectIntentFields) -> Self {
        let intent = Self::new(
            stored.id,
            stored.operation,
            stored.run,
            stored.tenant,
            stored.strategy,
            stored.admission_epoch,
        );
        match stored.binding {
            Some(binding) => intent.with_binding(binding),
            None => intent,
        }
    }
}

impl EffectIntent {
    /// Binds an intent to its run, tenant and runtime-supplied admission epoch.
    /// This record does not itself authorize dispatch.
    #[must_use]
    pub const fn new(
        id: EffectId,
        operation: OperationId,
        run: RunId,
        tenant: TenantId,
        strategy: ReconciliationStrategy,
        admission_epoch: SecurityEpoch,
    ) -> Self {
        Self(EffectIntentFields {
            id,
            operation,
            run,
            tenant,
            strategy,
            admission_epoch,
            binding: None,
        })
    }
    /// Attaches the display identity before the reservation is recorded.
    #[must_use]
    pub const fn with_binding(mut self, binding: crate::binding::EffectBinding) -> Self {
        self.0.binding = Some(binding);
        self
    }

    /// The local effect record identity.
    #[must_use]
    pub const fn id(&self) -> EffectId {
        self.0.id
    }

    /// The stable operation ID presented to the external endpoint; reused
    /// verbatim on every reconciliation attempt.
    #[must_use]
    pub const fn operation(&self) -> OperationId {
        self.0.operation
    }

    /// The run the effect belongs to.
    #[must_use]
    pub const fn run(&self) -> RunId {
        self.0.run
    }

    /// The tenant the effect belongs to.
    #[must_use]
    pub const fn tenant(&self) -> TenantId {
        self.0.tenant
    }

    /// The declared unified reconciliation metadata (R72).
    #[must_use]
    pub const fn strategy(&self) -> ReconciliationStrategy {
        self.0.strategy
    }

    /// The authority generation this reservation was admitted under
    /// (R87, D48). An effect is dispatchable only while it is still at that
    /// generation; see `larry_runtime::fence`.
    #[must_use]
    pub const fn admission_epoch(&self) -> SecurityEpoch {
        self.0.admission_epoch
    }

    /// The immutable display identity, when this is a resolved external effect.
    #[must_use]
    pub const fn binding(&self) -> Option<&crate::binding::EffectBinding> {
        self.0.binding.as_ref()
    }
}

/// The observed outcome of a dispatched effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(crate = "lgwks_std::json::serde"))]
#[non_exhaustive]
pub enum EffectOutcome {
    /// The endpoint confirmed success.
    Succeeded {
        /// The stable operation ID of the effect.
        operation: OperationId,
    },
    /// The endpoint confirmed failure (a definitive no, not an unknown).
    Failed {
        /// The stable operation ID of the effect.
        operation: OperationId,
    },
    /// The outcome is ambiguous: ambiguous timeout, crash or unsupported
    /// status. Never blindly retried; its disposition follows the declared
    /// strategy (R72, E56).
    Unknown {
        /// The stable operation ID of the effect.
        operation: OperationId,
    },
}

impl EffectOutcome {
    /// The stable operation ID this outcome refers to.
    #[must_use]
    pub const fn operation(&self) -> OperationId {
        match *self {
            Self::Succeeded { operation }
            | Self::Failed { operation }
            | Self::Unknown { operation } => operation,
        }
    }
}

/// The disposition recorded on a terminal receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(crate = "lgwks_std::json::serde"))]
#[non_exhaustive]
pub enum TerminalDisposition {
    /// The effect succeeded.
    Succeeded,
    /// The effect definitively failed.
    Failed,
    /// The outcome is unknown and the declared strategy makes the unknown
    /// permanent (requires-human or always-compensate) (R72, E56).
    UnknownPermanent,
    /// The effect was compensated through a new authorized effect; the
    /// original external state was reversed at the endpoint.
    Compensated,
}

impl TerminalDisposition {
    /// Stable canonical receipt tag, preserving recorded digest identities.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Succeeded => 0,
            Self::Failed => 1,
            Self::UnknownPermanent => 2,
            Self::Compensated => 3,
        }
    }
}

/// Resolves an observed outcome against the declared strategy into a
/// terminal disposition.
///
/// Returns `Some` only when the outcome may legitimately terminate the
/// effect's lifecycle:
///
/// - `Succeeded` and `Failed` outcomes always resolve.
/// - An `Unknown` outcome resolves only when the declared strategy makes
///   the unknown permanent (`RequiresHuman`, `AlwaysCompensate`).
/// - For `Queryable` and `IdempotentRetrySafe` strategies an unknown
///   outcome yields `None`: the effect stays open and must be resolved by
///   status query or a bounded retry — never by declaring victory or
///   failure (R72, E56).
#[must_use]
pub const fn terminal_disposition(
    outcome: EffectOutcome,
    strategy: ReconciliationStrategy,
) -> Option<TerminalDisposition> {
    match outcome {
        EffectOutcome::Succeeded { .. } => Some(TerminalDisposition::Succeeded),
        EffectOutcome::Failed { .. } => Some(TerminalDisposition::Failed),
        EffectOutcome::Unknown { .. } => {
            if strategy.unknown_outcome_is_permanent() {
                Some(TerminalDisposition::UnknownPermanent)
            } else {
                None
            }
        }
    }
}

/// What a [`TerminalReceipt`] holds, in memory and on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(crate = "lgwks_std::json::serde"))]
struct TerminalReceiptFields {
    /// Operation closed by this immutable receipt.
    operation: OperationId,
    /// Run that reserved the operation.
    run: RunId,
    /// Tenant owning the operation.
    tenant: TenantId,
    /// Recorded terminal result.
    disposition: TerminalDisposition,
    /// Identity binding the receipt's semantic fields.
    digest: ContentDigest,
}

/// The immutable terminal record of one effect's disposition.
///
/// Once constructed the receipt has no mutation API. Later evidence
/// produces a [`SupersedingResolution`] through [`TerminalReceipt::supersede`],
/// which reads the original and returns a new record that references it —
/// the original receipt's disposition is never rewritten in place
/// (Cell 04). A decode publishes it again and refuses a stored digest that
/// differs (larry#478).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(crate = "lgwks_std::json::serde"))]
#[cfg_attr(feature = "serde", serde(try_from = "TerminalReceiptFields"))]
pub struct TerminalReceipt(TerminalReceiptFields);

#[cfg(feature = "serde")]
impl TryFrom<TerminalReceiptFields> for TerminalReceipt {
    type Error = DecodeError;

    fn try_from(stored: TerminalReceiptFields) -> Result<Self, Self::Error> {
        let receipt = Self::built(
            stored.operation,
            stored.run,
            stored.tenant,
            stored.disposition,
            stored.digest.format(),
        );
        same_digest("terminal receipt", stored.digest, receipt.digest())?;
        Ok(receipt)
    }
}

impl TerminalReceipt {
    /// Publishes the durable terminal receipt for one effect.
    ///
    /// The receipt digest is computed over the operation ID, run, tenant
    /// and disposition (BLAKE3, deterministic), giving the superseding
    /// mechanism a stable reference to the exact record being superseded.
    #[must_use]
    pub fn publish(
        operation: OperationId,
        run: RunId,
        tenant: TenantId,
        disposition: TerminalDisposition,
    ) -> Self {
        Self::built(operation, run, tenant, disposition, DigestFormat::Framed)
    }

    /// [`TerminalReceipt::publish`] with the digest computed under `format`.
    fn built(
        operation: OperationId,
        run: RunId,
        tenant: TenantId,
        disposition: TerminalDisposition,
        format: DigestFormat,
    ) -> Self {
        let digest = ContentDigest::derive(
            format,
            DigestKind::TerminalReceipt,
            &[
                operation.as_bytes(),
                run.as_bytes(),
                tenant.as_bytes(),
                &[disposition.tag()],
            ],
        );
        Self(TerminalReceiptFields {
            operation,
            run,
            tenant,
            disposition,
            digest,
        })
    }

    /// The stable operation ID the receipt closes out.
    #[must_use]
    pub const fn operation(&self) -> OperationId {
        self.0.operation
    }

    /// The run the effect belonged to.
    #[must_use]
    pub const fn run(&self) -> RunId {
        self.0.run
    }

    /// The tenant the effect belonged to.
    #[must_use]
    pub const fn tenant(&self) -> TenantId {
        self.0.tenant
    }

    /// The recorded disposition.
    #[must_use]
    pub const fn disposition(&self) -> TerminalDisposition {
        self.0.disposition
    }

    /// The receipt's content digest — the reference a superseding
    /// resolution cites.
    #[must_use]
    pub const fn digest(&self) -> ContentDigest {
        self.0.digest
    }

    /// Appends a superseding resolution for later evidence.
    ///
    /// This is an append, not a rewrite: the original receipt is only
    /// read, and the returned record cites its digest. A success is never
    /// rewritten into a failure (or back) in place (Cell 04).
    #[must_use]
    pub fn supersede(&self, disposition: TerminalDisposition) -> SupersedingResolution {
        SupersedingResolution {
            supersedes: self.0.digest,
            operation: self.0.operation,
            disposition,
        }
    }
}

/// A resolution record appended after a terminal receipt, citing the
/// receipt it supersedes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(crate = "lgwks_std::json::serde"))]
pub struct SupersedingResolution {
    /// Original receipt identity; history is never overwritten.
    supersedes: ContentDigest,
    /// Operation for which later evidence was received.
    operation: OperationId,
    /// Disposition supported by the later evidence.
    disposition: TerminalDisposition,
}

impl SupersedingResolution {
    /// The digest of the receipt this resolution supersedes.
    #[must_use]
    pub const fn supersedes(&self) -> ContentDigest {
        self.supersedes
    }

    /// The stable operation ID of the superseded receipt.
    #[must_use]
    pub const fn operation(&self) -> OperationId {
        self.operation
    }

    /// The superseding disposition.
    #[must_use]
    pub const fn disposition(&self) -> TerminalDisposition {
        self.disposition
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admitted::admitted;

    fn op(byte: u8) -> OperationId {
        admitted(OperationId::from_bytes, [byte; 16])
    }

    fn run() -> RunId {
        admitted(RunId::from_bytes, [0x11; 16])
    }

    fn tenant() -> TenantId {
        admitted(TenantId::from_bytes, [0x22; 16])
    }

    fn intent(strategy: ReconciliationStrategy) -> EffectIntent {
        EffectIntent::new(
            admitted(EffectId::from_bytes, [0x33; 16]),
            op(9),
            run(),
            tenant(),
            strategy,
            SecurityEpoch::INITIAL,
        )
    }

    #[test]
    fn intents_are_reserved_before_dispatch_with_a_stable_operation_id() {
        let reserved = intent(ReconciliationStrategy::Queryable);
        assert_eq!(reserved.operation(), op(9));
        assert_eq!(reserved.run(), run());
        assert_eq!(reserved.tenant(), tenant());
    }

    #[test]
    fn r72_every_strategy_declares_its_reconciliation_action_and_unknown_permanence() {
        let cases = [
            (
                ReconciliationStrategy::Queryable,
                ReconciliationAction::Observe,
                false,
            ),
            (
                ReconciliationStrategy::IdempotentRetrySafe,
                ReconciliationAction::RetryBounded {
                    max_attempts: MAX_EFFECT_ATTEMPTS,
                },
                false,
            ),
            (
                ReconciliationStrategy::RequiresHuman,
                ReconciliationAction::LeaveUnknown,
                true,
            ),
            (
                ReconciliationStrategy::AlwaysCompensate,
                ReconciliationAction::LeaveUnknown,
                true,
            ),
        ];
        for (strategy, retry, permanent) in cases {
            assert_eq!(
                strategy.reconciliation_action(MAX_EFFECT_ATTEMPTS),
                retry,
                "{strategy:?}"
            );
            assert_eq!(
                strategy.unknown_outcome_is_permanent(),
                permanent,
                "{strategy:?}"
            );
        }
    }

    #[test]
    fn r72_unknown_under_requires_human_is_a_declared_permanent_disposition() {
        let outcome = EffectOutcome::Unknown { operation: op(1) };
        assert_eq!(
            terminal_disposition(outcome, ReconciliationStrategy::RequiresHuman),
            Some(TerminalDisposition::UnknownPermanent)
        );
        // It is a terminal disposition, not a retry authorization.
        assert_eq!(
            ReconciliationStrategy::RequiresHuman.reconciliation_action(MAX_EFFECT_ATTEMPTS),
            ReconciliationAction::LeaveUnknown
        );
    }

    #[test]
    fn r72_unknown_under_always_compensate_is_permanent_and_compensation_is_a_new_effect() {
        let outcome = EffectOutcome::Unknown { operation: op(1) };
        assert_eq!(
            terminal_disposition(outcome, ReconciliationStrategy::AlwaysCompensate),
            Some(TerminalDisposition::UnknownPermanent)
        );
        // Compensation would be recorded as a new intent with its own
        // operation ID, never as a rewrite of the original effect.
        let compensation = intent(ReconciliationStrategy::AlwaysCompensate);
        assert_ne!(compensation.operation(), outcome.operation());
    }

    #[test]
    fn r72_unknown_under_queryable_is_not_terminal_yet() {
        let outcome = EffectOutcome::Unknown { operation: op(1) };
        assert_eq!(
            terminal_disposition(outcome, ReconciliationStrategy::Queryable),
            None,
            "a queryable unknown must stay open for status query"
        );
        assert_eq!(
            terminal_disposition(outcome, ReconciliationStrategy::IdempotentRetrySafe),
            None,
            "a retry-safe unknown must stay open for a bounded retry"
        );
    }

    #[test]
    fn definitive_outcomes_resolve_under_every_strategy() {
        for strategy in [
            ReconciliationStrategy::Queryable,
            ReconciliationStrategy::IdempotentRetrySafe,
            ReconciliationStrategy::RequiresHuman,
            ReconciliationStrategy::AlwaysCompensate,
        ] {
            assert_eq!(
                terminal_disposition(EffectOutcome::Succeeded { operation: op(1) }, strategy),
                Some(TerminalDisposition::Succeeded)
            );
            assert_eq!(
                terminal_disposition(EffectOutcome::Failed { operation: op(1) }, strategy),
                Some(TerminalDisposition::Failed)
            );
        }
    }

    #[test]
    fn terminal_receipts_are_immutable_and_supersede_by_append() {
        let receipt =
            TerminalReceipt::publish(op(1), run(), tenant(), TerminalDisposition::Succeeded);
        let original_digest = receipt.digest();
        let resolution = receipt.supersede(TerminalDisposition::Failed);
        // The original receipt is untouched: no in-place rewrite.
        assert_eq!(receipt.disposition(), TerminalDisposition::Succeeded);
        assert_eq!(receipt.digest(), original_digest);
        // The resolution cites exactly the record it supersedes.
        assert_eq!(resolution.supersedes(), original_digest);
        assert_eq!(resolution.operation(), op(1));
        assert_eq!(resolution.disposition(), TerminalDisposition::Failed);
        // Superseding twice chains references, not mutations.
        let second = receipt.supersede(TerminalDisposition::Compensated);
        assert_eq!(second.supersedes(), original_digest);
        assert_eq!(receipt.disposition(), TerminalDisposition::Succeeded);
    }
}
