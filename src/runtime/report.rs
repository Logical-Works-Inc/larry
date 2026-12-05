//! What one tick did: the report `Runtime::tick` returns.

use crate::contracts::effect::{EffectOutcome, TerminalReceipt};
use crate::contracts::ids::{CommandId, OperationId, RunId};
use crate::contracts::replay::DenialReason;
use crate::runtime::FenceRefusal;
use crate::runtime::error::RuntimeError;

/// What one tick did, in stage order.
#[derive(Debug, Default)]
pub struct TickReport {
    /// First-time command admissions in this tick.
    pub(super) admitted: Vec<CommandId>,
    /// Operations authorized in this tick.
    pub(super) authorized: Vec<OperationId>,
    /// Authorization refusals with their deterministic reasons.
    pub(super) denied: Vec<(OperationId, DenialReason)>,
    /// Owner outcomes observed in this tick.
    pub(super) outcomes: Vec<(OperationId, EffectOutcome)>,
    /// Operations processed by reconciliation.
    pub(super) reconciled: Vec<OperationId>,
    /// Terminal receipts published in this tick.
    pub(super) receipts: Vec<TerminalReceipt>,
    /// Mutating reaches refused by the freshness fence.
    pub(super) fenced: Vec<(OperationId, FenceRefusal)>,
    /// One command's, effect's or run's typed refusal. The tick recorded it
    /// and went on; only the journal's and the clock's own refusals end a tick
    /// (larry#329).
    pub(super) refused: Vec<(TickItem, RuntimeError)>,
}

/// The one item a [`TickReport::refused`] entry belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum TickItem {
    /// A command being admitted or reduced.
    Command(CommandId),
    /// An effect being dispatched or reconciled.
    Effect(OperationId),
    /// A run's own lifecycle step, such as finishing a cancellation.
    Run(RunId),
}

impl TickReport {
    /// Commands admitted for the first time this tick.
    #[must_use]
    pub fn admitted(&self) -> &[CommandId] {
        &self.admitted
    }

    /// Effects the gate authorized this tick.
    #[must_use]
    pub fn authorized(&self) -> &[OperationId] {
        &self.authorized
    }

    /// Effects the gate denied, with the deterministic first-failing reason.
    #[must_use]
    pub fn denied(&self) -> &[(OperationId, DenialReason)] {
        &self.denied
    }

    /// Outcomes observed this tick.
    #[must_use]
    pub fn outcomes(&self) -> &[(OperationId, EffectOutcome)] {
        &self.outcomes
    }

    /// Effects reconciled this tick.
    #[must_use]
    pub fn reconciled(&self) -> &[OperationId] {
        &self.reconciled
    }

    /// Terminal receipts published this tick.
    #[must_use]
    pub fn receipts(&self) -> &[TerminalReceipt] {
        &self.receipts
    }

    /// Mutating reaches the freshness fence refused this tick, with the
    /// first-failing reason (R87, E71).
    ///
    /// A fenced effect is not a failed effect. Nothing was sent, so nothing
    /// was recorded: no outcome, no receipt and no run-state change. The
    /// effect stays visibly open, which is the only truthful state for one
    /// that was reserved and never dispatched.
    #[must_use]
    pub fn fenced(&self) -> &[(OperationId, FenceRefusal)] {
        &self.fenced
    }

    /// One command's, effect's or run's typed refusal, in the order the tick
    /// refused them.
    ///
    /// The tick recorded each one and went on. Only the journal's own refusal
    /// (a full or refused file) and a clock that cannot be placed end the
    /// tick, so one tenant's refused command never skips reconciliation or
    /// cancellation for another tenant (larry#329).
    #[must_use]
    pub fn refused(&self) -> &[(TickItem, RuntimeError)] {
        &self.refused
    }

    /// Whether the tick changed nothing.
    ///
    /// A refused reach is a non-event: it wrote no journal entry, dispatched
    /// nothing and published nothing. A tick whose only activity was fence
    /// refusals is therefore idle, and [`TickReport::fenced`] is where the
    /// refusal is read. A recorded per-item denial is not idle: it is an
    /// answer the operator must read.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.admitted.is_empty()
            && self.authorized.is_empty()
            && self.denied.is_empty()
            && self.reconciled.is_empty()
            && self.receipts.is_empty()
            && self.refused.is_empty()
    }
}
