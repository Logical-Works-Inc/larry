//! The typed payloads carried by recorded events.
//!
//! `contracts::event::EventKind` is a closed vocabulary; the specification owns
//! it and this crate may not extend it (a new kind is a specification change,
//! as ADR 0078 recorded for `CommandRefused`). Each payload here is the body of
//! exactly one of those kinds, encoded as JSON through the `lgwks_std/json` edge
//! (the same serde re-export `larry-contracts` uses).
//!
//! The payloads are chosen so that the journal is *self-checking*: a
//! [`TransitionPayload`] carries both the event offered and the state the
//! reducer claimed, so a fold re-derives the transition from the pure algebra
//! and surfaces a mismatch instead of trusting the record.
//! [`IntentPayload`] carries the [`ReplayRecord`] — the pinned authorization
//! inputs and the decision they produced — so replaying the journal re-derives
//! every authorization bit-identically (R71, D36, E55).

use std::collections::BTreeSet;

use crate::contracts::authority::{BudgetUnit, Grant, Scope, SecurityEpoch};
use crate::contracts::command::CommandKind;
use crate::contracts::effect::{
    EffectIntent, EffectOutcome, ReconciliationStrategy, TerminalReceipt,
};
use crate::contracts::error::AuthorityError;
use crate::contracts::ids::{CommandId, EffectId, OperationId, RunId, TenantId, WorkerId};
use crate::contracts::replay::ReplayRecord;
use crate::contracts::state::{RunState, TransitionEvent};
use lgwks_std::json::serde::{Deserialize, Serialize};

/// The body of a `Submit` or `Cancel` command.
///
/// A command envelope carries identity, tenant and causal parents but no run,
/// so the run a command targets is part of its content. Decoding this body is
/// what tells the runtime which run the command steers.
///
/// Nothing here is an authority claim: `cost` and `required_scopes` are what
/// the work *declares*, and the gate is what decides whether the declaration
/// is allowed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[non_exhaustive]
pub struct WorkProposal {
    /// The run the work belongs to.
    run: RunId,
    /// The tenant the body claims the run belongs to.
    ///
    /// A declaration, and one the runtime does not consult: the run's tenant
    /// is read from the runtime's own run table, exactly as the admission
    /// epoch is read from the dispatch fence, so a hostile generator cannot
    /// record an effect — or re-attribute a run after a restart — to a tenant
    /// it does not own (D42, E63). The field stays because the body is the
    /// caller's declaration of its own intent, not because the runtime trusts
    /// it.
    tenant: TenantId,
    /// The stable operation identity presented to the endpoint.
    operation: OperationId,
    /// The scopes the effect requires; every one must pass the gate.
    required_scopes: BTreeSet<Scope>,
    /// The declared cost. Crate-visible so the admission tests can declare a changed body; every
    /// caller outside the crate reads it through [`WorkProposal::cost`].
    pub(crate) cost: u64,
    /// The unit the cost is denominated in.
    unit: BudgetUnit,
    /// The declared reconciliation strategy (R72), crate-visible for the same tests.
    pub(crate) strategy: ReconciliationStrategy,
}

impl WorkProposal {
    /// Declares work; the runtime still supplies and validates its authority.
    #[must_use]
    pub const fn new(
        run: RunId,
        tenant: TenantId,
        operation: OperationId,
        required_scopes: BTreeSet<Scope>,
        cost: u64,
        unit: BudgetUnit,
        strategy: ReconciliationStrategy,
    ) -> Self {
        Self {
            run,
            tenant,
            operation,
            required_scopes,
            cost,
            unit,
            strategy,
        }
    }

    /// Returns the declared scope requirements without allowing mutation.
    #[must_use]
    pub fn required_scopes(&self) -> &BTreeSet<Scope> {
        &self.required_scopes
    }

    /// Refuses work that names no scope before anything moves for it: the gate
    /// would refuse to build its effect (larry#476).
    pub(crate) fn ensure_scoped(&self) -> Result<(), AuthorityError> {
        if self.required_scopes.is_empty() {
            return Err(AuthorityError::NoScope);
        }
        Ok(())
    }

    /// The run the work belongs to.
    #[must_use]
    pub const fn run(&self) -> RunId {
        self.run
    }

    /// The tenant the body claims the run belongs to (a declaration only).
    #[must_use]
    pub const fn tenant(&self) -> TenantId {
        self.tenant
    }

    /// The stable operation identity presented to the endpoint.
    #[must_use]
    pub const fn operation(&self) -> OperationId {
        self.operation
    }

    /// The declared cost.
    #[must_use]
    pub const fn cost(&self) -> u64 {
        self.cost
    }

    /// The unit the declared cost is denominated in.
    #[must_use]
    pub const fn unit(&self) -> BudgetUnit {
        self.unit
    }

    /// The intent this proposal reserves, for `tenant`, admitted under
    /// `admission_epoch`.
    ///
    /// The local effect identity is derived from the stable operation
    /// identity, so the two are never accidentally swapped and a resumed run
    /// reconstructs the same local identity it recorded.
    ///
    /// `tenant` and `admission_epoch` are arguments rather than fields of this
    /// type on purpose, and for the same reason. Every other value here is
    /// *declared* by the work and then checked by the gate; neither the
    /// security generation nor the run's tenant is declarable at all. Both
    /// come from protected runtime state — the dispatch fence and the run
    /// table — so a hostile generator composing this payload cannot choose the
    /// security generation it is admitted under, and cannot name a generation
    /// that would survive a revocation it should not survive, or a tenant it
    /// does not own (D42, E63).
    #[must_use]
    pub fn intent(&self, tenant: TenantId, admission_epoch: SecurityEpoch) -> EffectIntent {
        EffectIntent::new(
            EffectId::of_operation(self.operation),
            self.operation,
            self.run,
            tenant,
            self.strategy,
            admission_epoch,
        )
    }
}

/// The body of an [`EventKind::CommandAccepted`](crate::contracts::event::EventKind::CommandAccepted)
/// record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[non_exhaustive]
pub struct CommandAcceptedPayload {
    /// The accepted command identity.
    pub command: CommandId,
    /// The run the command targets.
    pub run: RunId,
    /// The command class.
    pub kind: CommandKind,
}

/// The body of an [`EventKind::StateTransition`](crate::contracts::event::EventKind::StateTransition)
/// record.
///
/// `from` and `to` are the reducer's claim; a fold re-derives `to` from
/// `from` and `event` through `state::transition` and refuses a mismatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[non_exhaustive]
pub struct TransitionPayload {
    /// The event offered to the algebra.
    pub event: TransitionEvent,
    /// The state the run was in.
    pub from: RunState,
    /// The state the algebra produced.
    pub to: RunState,
}

/// The body of an [`EventKind::EffectIntentRecorded`](crate::contracts::event::EventKind::EffectIntentRecorded)
/// record: the durable reservation, written before dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[non_exhaustive]
pub struct IntentPayload {
    /// The reserved intent, including its stable operation ID and declared
    /// reconciliation strategy.
    pub intent: EffectIntent,
    /// The pinned authorization inputs and the decision they produced. This
    /// is what makes the journal replayable (E55).
    pub authorization: ReplayRecord,
}

/// What the journal holds for an intent: its [`IntentPayload`] and, beside it,
/// the grant a displayed effect was admitted under, so a retry after a restart
/// is judged against it (larry#477).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(crate) struct JournaledIntent {
    /// The public payload, its fields at the record's top level.
    #[serde(flatten)]
    pub(crate) body: IntentPayload,
    /// Absent for an effect with no displayed target, and in a journal written
    /// before the record carried it; a bound effect without it is not sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) presentation: Option<Presentation>,
}

/// One grant and the worker that presented it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(crate) struct Presentation {
    /// The one grant the effect was displayed under.
    pub(crate) grant: Grant,
    /// The host-authenticated principal, or the holder the display was made for.
    pub(crate) holder: WorkerId,
}

/// The body of an [`EventKind::EffectOutcomeRecorded`](crate::contracts::event::EventKind::EffectOutcomeRecorded)
/// record: what the owner reported.
///
/// `dispatches` is how many times the owner had been asked to perform the
/// effect when it reported this outcome, and it is what makes the dispatch
/// budget a fold over the journal rather than live state a restart recharges
/// (larry#182). A record that does not carry it — one written before larry#182
/// — restores as if the whole budget were spent, because the journal cannot
/// prove the effect was dispatched fewer times than allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[non_exhaustive]
pub struct OutcomePayload {
    /// The intent the outcome belongs to, carried so the fold can resolve the
    /// disposition without a separate lookup table.
    pub intent: EffectIntent,
    /// The observed outcome.
    pub outcome: EffectOutcome,
    /// How many dispatches this runtime had made when the outcome was recorded.
    #[serde(default = "spent_budget")]
    pub dispatches: u8,
}

/// The dispatch count an old record with no attempt number restores as: the
/// whole budget spent. The journal cannot prove the effect was dispatched
/// fewer times, so the fail-closed answer is that it may have used every
/// attempt (larry#182).
const fn spent_budget() -> u8 {
    crate::contracts::effect::MAX_EFFECT_ATTEMPTS
}

/// The body of an [`EventKind::TerminalReceiptPublished`](crate::contracts::event::EventKind::TerminalReceiptPublished)
/// record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[non_exhaustive]
pub struct ReceiptPayload {
    /// The immutable terminal receipt.
    pub receipt: TerminalReceipt,
}

/// Why a durably accepted command never ran.
///
/// The command's `CommandAccepted` fact is authoritative, so a refusal that
/// leaves it in the journal must outlive the process too: a restart reads the
/// reason from the record rather than from a report the dead process held
/// (larry#371, ADR 0078).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[non_exhaustive]
pub enum CommandRefusal {
    /// The display the command was admitted with named a security epoch the
    /// fence has since left, so the reduce dispatched nothing.
    StaleDisplayEpoch,
    /// The proposal named an operation id this runtime already holds for some
    /// effect, of any tenant, so its run never moved (larry#198).
    DuplicateOperation,
    /// The proposal named no scope, so there was nothing to authorize it
    /// against and its run never moved (larry#476).
    NoScope,
}

/// The body of a [`EventKind::CommandRefused`](crate::contracts::event::EventKind::CommandRefused)
/// record: the command, its run and the typed reason it never ran.
///
/// Crate-private: the journal is the only reader, and the public view of the
/// fact is [`crate::runtime::projection::FoldProjection::refusals`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[non_exhaustive]
pub(crate) struct CommandRefusedPayload {
    /// The accepted command that never ran.
    pub(crate) command: CommandId,
    /// The run the command targets.
    pub(crate) run: RunId,
    /// The typed reason it never ran.
    pub(crate) reason: CommandRefusal,
}

impl CommandAcceptedPayload {
    /// Records a command's accepted target and kind.
    #[must_use]
    pub const fn new(command: CommandId, run: RunId, kind: CommandKind) -> Self {
        Self { command, run, kind }
    }
}

impl TransitionPayload {
    /// Records a transition and the states independently checked by replay.
    #[must_use]
    pub const fn new(event: TransitionEvent, from: RunState, to: RunState) -> Self {
        Self { event, from, to }
    }
}

impl IntentPayload {
    /// Records a reservation and the authorization inputs that justified it.
    #[must_use]
    pub const fn new(intent: EffectIntent, authorization: ReplayRecord) -> Self {
        Self {
            intent,
            authorization,
        }
    }
}

impl OutcomePayload {
    /// Records an owner's observation for the reserved intent, made after
    /// `dispatches` reaches.
    #[must_use]
    pub const fn new(intent: EffectIntent, outcome: EffectOutcome, dispatches: u8) -> Self {
        Self {
            intent,
            outcome,
            dispatches,
        }
    }
}

impl ReceiptPayload {
    /// Wraps an immutable terminal receipt for journal encoding.
    #[must_use]
    pub const fn new(receipt: TerminalReceipt) -> Self {
        Self { receipt }
    }
}
