//! The runtime's private witnesses: which tenant owns a run, what the runtime
//! knows about each reserved effect, and which way it is about to reach an owner.

use std::time::SystemTime;

use crate::contracts::effect::{EffectIntent, TerminalDisposition};
use crate::contracts::ids::TenantId;
use lgwks_runtime::kernel::effect::EffectKey;
use lgwks_runtime::kernel::retry::DedupScope;

/// A run the runtime is tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RunLive {
    /// Tenant established by command admission.
    pub(super) tenant: TenantId,
}

/// Whether a disposition ends an effect for good, so it leaves the live table.
/// A permanent unknown does not: it stays unresolved and holds a correction.
pub(super) const fn closes(disposition: TerminalDisposition) -> bool {
    matches!(
        disposition,
        TerminalDisposition::Succeeded
            | TerminalDisposition::Failed
            | TerminalDisposition::Compensated
    )
}

/// An effect the runtime has reserved and not closed for good (larry#809).
#[derive(Debug, Clone)]
pub(super) struct LiveEffect {
    /// Durable reservation associated with this live witness.
    pub(super) intent: EffectIntent,
    /// Tenant partition of the dedup contract, built once at reservation or restore (larry#870).
    pub(super) dedup_scope: DedupScope,
    /// The authority lease a mutating reach presents (larry#77).
    pub(super) proof: crate::runtime::gate::Proof,
    /// The grant the effect was displayed under, judged again before every
    /// mutating reach (larry#477); `None` when nothing was displayed.
    pub(super) boundary: Option<super::boundary::Boundary>,
    /// Whether this effect may have reached its owner. Set when a mutating
    /// reach is actually taken, and set by `restore` for every recorded
    /// reservation, because the journal proves the effect was reserved and
    /// cannot prove it was never sent.
    ///
    /// This is the witness the journal does not carry. `EventKind` has no
    /// "dispatched" fact, so a journal alone cannot tell a refused reach from
    /// a crash inside the dispatch window; the live table can, because a
    /// refused reach calls no owner at all and this flag is set only on a call
    /// that happened. It is what keeps an endpoint's answer from being read as
    /// evidence about an effect that never left the process.
    pub(super) sent: bool,
    /// The key the last mutating reach warranted and handed the owner, `None`
    /// until this process takes one. The retry rule compares it with the intent
    /// a resend would carry, so a changed intent is never resent (larry#197).
    pub(super) dispatched: Option<EffectKey>,
    /// How many times the owner has been asked to *perform* the effect. Bounded
    /// by `MAX_EFFECT_ATTEMPTS` for strategies that declare retry safe.
    pub(super) dispatches: u8,
    /// How many times the owner has been asked *what happened*. Bounded
    /// separately, because reconciliation is not retry: a crash must not stop
    /// a queryable effect from ever being queried.
    pub(super) reconciliations: u8,
    /// The tick the effect was dispatched in. Reconciliation may not run in
    /// that same tick: an effect is only `Unknown` because time passed, so
    /// querying an endpoint in the instant it was called would be a fabricated
    /// timeout rather than an observed one.
    pub(super) dispatched_at_tick: u64,
    /// The instant the authorization pinned its observation (E30). With
    /// `valid_until`, the effect's authority lease, which bounds a retry.
    pub(super) admitted_at: SystemTime,
    /// The end of the authority's validity (E30). A retry past it is refused,
    /// because the approval behind the effect no longer stands.
    pub(super) valid_until: SystemTime,
}

/// Which way the runtime is about to reach the owner.
///
/// The distinction is the whole of the fence's scope, so it is a type rather
/// than a boolean argument at the call site: `Mutate` can change the world
/// outside this process and is fenced; `Observe` cannot and is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnerReach {
    /// Cause, or re-cause, an external change.
    Mutate,
    /// Ask what already happened.
    Observe,
}
