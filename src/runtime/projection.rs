//! The projection backend: the runtime's view of the journal.
//!
//! The runtime never reads state directly; it reads through [`ProjectionBackend`]. The only
//! implementation is [`FoldProjection`]: `lgwks_runtime::ecs::RecordProjection` holds one
//! [`RunView`] row per run in `RunId` order, and [`RunFold`] says what each recorded fact means
//! (larry#79). Everything it keeps is ordered, so no operation depends on hash iteration order. The
//! journal stays the authority (D04), and the reducer, the journal and the effect lifecycle
//! reference no world.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use lgwks_runtime::ecs::{ProjectionError, RecordFold, RecordProjection};
use lgwks_runtime::kernel::journal::RecordEntry;
use lgwks_std::json::from_slice;

use crate::contracts::authority::Grant;
use crate::contracts::effect::{
    EffectIntent, EffectOutcome, TerminalDisposition, TerminalReceipt, terminal_disposition,
};
use crate::contracts::event::{Event, EventKind, EventSequence};
use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId, WorkerId};
use crate::contracts::replay::{EffectRequest, ReplayRecord};
use crate::contracts::state::{RunState, transition};

use crate::runtime::error::RuntimeError;
use crate::runtime::journal::{Journal, JournalEntry};
use crate::runtime::payload::{
    CommandAcceptedPayload, CommandRefusal, CommandRefusedPayload, JournaledIntent, OutcomePayload,
    Presentation, ReceiptPayload, TransitionPayload,
};

/// Where one effect stands, as far as the journal records.
///
/// There is deliberately no `Dispatched` variant. `contracts::event::EventKind`
/// is a closed vocabulary with no "dispatched" fact, and that is the point:
/// the dangerous window is between the durable reservation and the observed
/// outcome, and an effect that crashed inside it must read as *reserved* —
/// "may have happened" — rather than as dispatched-and-therefore-known. A
/// recovered run therefore cannot mistake a crash for a non-event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EffectPhase {
    /// A durable intent exists; the effect may or may not have reached the
    /// endpoint.
    Reserved,
    /// An outcome was recorded.
    Observed {
        /// What the owner reported.
        outcome: EffectOutcome,
    },
    /// The outcome resolved to a terminal disposition; a receipt exists.
    Reconciled {
        /// The recorded disposition.
        disposition: TerminalDisposition,
    },
}

/// The read-only view the runtime and its callers use.
pub trait ProjectionBackend {
    /// An empty view bounded to `capacity` runs.
    ///
    /// The runtime builds its projection through this, never `Default::default()`,
    /// so the view's own ceiling is the run table's (larry#212). A backend that
    /// keeps no capacity answers with its empty view.
    fn with_capacity(capacity: usize) -> Self
    where
        Self: Sized;

    /// Discards the current view and re-derives it from the whole journal. A refused
    /// journal leaves the view as it was.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Codec`] for an undecodable payload,
    /// [`RuntimeError::FoldDivergence`] when a recorded transition disagrees
    /// with the pure algebra or the folded state, and
    /// [`RuntimeError::ForgedRecord`] or
    /// [`RuntimeError::ReceiptAlreadyPublished`] when an outcome or receipt
    /// claims what the records before it do not support (larry#486).
    fn rebuild(&mut self, journal: &Journal) -> Result<(), RuntimeError>;

    /// Whether [`ProjectionBackend::apply`] would take `event`, asked before the journal
    /// writes it, so no fact is recorded that the view cannot hold (larry#79). Nothing
    /// changes, and a refusal here is the one fact's alone.
    ///
    /// # Errors
    ///
    /// Same conditions as [`ProjectionBackend::rebuild`],
    /// [`RuntimeError::RunLimitReached`] for a new run on a full view, and
    /// [`RuntimeError::ViewStopped`] after a refusal by [`ProjectionBackend::apply`].
    fn admit(&self, event: &Event) -> Result<(), RuntimeError>;

    /// Folds one recorded fact into the view.
    ///
    /// # Errors
    ///
    /// Same conditions as [`ProjectionBackend::admit`], and a refused event leaves the
    /// view as it was.
    fn apply(&mut self, event: &Event) -> Result<(), RuntimeError>;

    /// The current state of `run` while the view tracks it. A retired run has
    /// left the view: [`crate::runtime::Runtime::status`] answers it
    /// (larry#786).
    fn run_state(&self, run: RunId) -> Option<RunState>;

    /// The tenant `run` was recorded under, as the *event* carried it.
    ///
    /// This is the run's tenant for every purpose, including recovery: it is
    /// the value the runtime wrote into the run's own records, not a value
    /// inferred from an effect intent (whose `tenant` is declared by the
    /// submitting proposal). Restoration rebuilds the run table from this, so
    /// a run whose recorded history reserved no effect is still attributable
    /// to its tenant (D04, D42).
    fn run_tenant(&self, run: RunId) -> Option<TenantId>;

    /// How many runs the view tracks.
    fn run_count(&self) -> usize;

    /// Where `operation` stands.
    fn effect_phase(&self, operation: OperationId) -> Option<EffectPhase>;

    /// The run that recorded `operation`, if the journal has an intent for it.
    fn effect_run(&self, operation: OperationId) -> Option<RunId>;

    /// How many dispatches the journal records for `operation`, or the whole
    /// budget when a record cannot prove a lower count (larry#182).
    ///
    /// This is the count `restore` spends, so a restart continues the budget
    /// the journal recorded rather than resetting it. An operation the journal
    /// never recorded an outcome for proves nothing, so the answer is the
    /// whole budget.
    fn dispatches(&self, operation: OperationId) -> u8;

    /// How many effects the view tracks for `run`.
    fn effect_count(&self, run: RunId) -> usize;

    /// Every published terminal receipt, in publication order.
    fn receipts(&self) -> &[TerminalReceipt];

    /// Whether the journal has published a receipt for `operation`.
    fn has_receipt(&self, operation: OperationId) -> bool;

    /// Whether the journal has published a receipt for any effect of `run`.
    /// A full run share asks this of each of its rows, so the answer may not
    /// walk the receipt list (larry#839).
    fn has_run_receipt(&self, run: RunId) -> bool;

    /// Every recorded authorization, in decision order. Replaying this slice
    /// through `replay::replay_log` re-derives each decision from its own
    /// pinned inputs (R71, E55).
    fn authorizations(&self) -> &[ReplayRecord];

    /// Every recorded intent's cost, summed for the tenant its recorded event
    /// named (larry#208).
    ///
    /// The runtime keeps one budget per tenant, so `restore` re-derives each
    /// counter from these sums rather than from one pooled total. The tenant
    /// is the one the run's event carried, never the one the intent declared.
    /// This allocates and is called on the recovery path only.
    fn reserved_by_tenant(&self) -> BTreeMap<TenantId, u64>;

    /// Every reserved intent, in reservation order. Restoration rebuilds the
    /// live effect table from this, which is why recovery needs no side
    /// channel beyond the journal.
    fn intents(&self) -> &[EffectIntent];

    /// The grant a displayed effect was recorded under, who presented it and
    /// the request it was authorized for; `None` for an effect recorded with
    /// no grant. Restoration rebuilds the effect boundary check from this
    /// (larry#477).
    fn presented(&self, operation: OperationId) -> Option<(&Grant, WorkerId, &EffectRequest)>;

    /// Every tracked run. This allocates and is called on the recovery path,
    /// not per tick.
    fn run_ids(&self) -> Vec<RunId>;
}

/// The per-run view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunView {
    /// State re-derived from recorded transitions.
    state: RunState,
    /// Tenant recorded by the run's events.
    tenant: Option<TenantId>,
    /// Last folded event sequence.
    last_sequence: Option<crate::contracts::event::EventSequence>,
    /// Effect phases keyed in deterministic operation order.
    effects: BTreeMap<OperationId, EffectPhase>,
    /// How many dispatches each effect's recorded outcomes prove, keyed like
    /// `effects` (larry#182).
    dispatches: BTreeMap<OperationId, u8>,
    /// Count of accepted commands folded for this run.
    commands: usize,
}

impl Default for RunView {
    fn default() -> Self {
        Self {
            state: RunState::Draft,
            tenant: None,
            last_sequence: None,
            effects: BTreeMap::new(),
            dispatches: BTreeMap::new(),
            commands: 0,
        }
    }
}

impl RunView {
    /// The run's current state.
    #[must_use]
    pub const fn state(&self) -> RunState {
        self.state
    }

    /// The tenant the run's recorded events carry, if any event named it.
    #[must_use]
    pub const fn tenant(&self) -> Option<TenantId> {
        self.tenant
    }

    /// The last recorded sequence for the run.
    #[must_use]
    pub const fn last_sequence(&self) -> Option<crate::contracts::event::EventSequence> {
        self.last_sequence
    }

    /// How many commands the run has accepted.
    #[must_use]
    pub const fn commands(&self) -> usize {
        self.commands
    }

    /// Every effect the run reserved.
    #[must_use]
    pub fn effects(&self) -> &BTreeMap<OperationId, EffectPhase> {
        &self.effects
    }

    /// The dispatch count the run's recorded outcomes prove for `operation`.
    #[must_use]
    pub fn dispatches(&self, operation: OperationId) -> Option<u8> {
        self.dispatches.get(&operation).copied()
    }
}

/// One recorded event with its payload read, so the rules and the fold judge one value.
#[derive(Debug)]
struct Fact {
    /// The tenant the event carries.
    tenant: TenantId,
    /// The run the event belongs to.
    run: RunId,
    /// The event's place in its run.
    sequence: EventSequence,
    /// What the event says.
    body: Body,
}

/// What an event says, by its kind.
#[derive(Debug)]
enum Body {
    /// A command was accepted.
    Accepted(CommandAcceptedPayload),
    /// The run moved.
    Moved(TransitionPayload),
    /// An effect was reserved.
    Reserved(Box<JournaledIntent>),
    /// An outcome was observed.
    Observed(Box<OutcomePayload>),
    /// A terminal receipt was published.
    Closed(ReceiptPayload),
    /// An accepted command never ran.
    Refused(CommandRefusedPayload),
}

impl Fact {
    /// Reads `event`'s payload by its kind.
    fn read(event: &Event) -> Result<Self, RuntimeError> {
        let payload = event.payload();
        let body = match event.kind() {
            EventKind::CommandAccepted => Body::Accepted(from_slice(payload)?),
            EventKind::StateTransition => Body::Moved(from_slice(payload)?),
            EventKind::EffectIntentRecorded => Body::Reserved(Box::new(from_slice(payload)?)),
            EventKind::EffectOutcomeRecorded => Body::Observed(Box::new(from_slice(payload)?)),
            EventKind::TerminalReceiptPublished => Body::Closed(from_slice(payload)?),
            EventKind::CommandRefused => Body::Refused(from_slice(payload)?),
        };
        Ok(Self {
            tenant: event.tenant(),
            run: event.run(),
            sequence: event.sequence(),
            body,
        })
    }

    /// Refuses the fact when `holds` is false.
    fn claim(&self, holds: bool, claim: &'static str) -> Result<(), RuntimeError> {
        if holds {
            Ok(())
        } else {
            Err(RuntimeError::ForgedRecord {
                run: self.run,
                claim,
            })
        }
    }
}

/// What each recorded fact means to its run's row, and what the history holds beside the rows.
#[derive(Debug, Default)]
struct RunFold {
    /// The run that reserved each operation, used by the tick's hot effect
    /// lookups, and the intent it reserved, which its later records must match.
    operation_runs: BTreeMap<OperationId, (RunId, EffectIntent)>,
    /// Terminal receipts in recorded order.
    receipts: Vec<TerminalReceipt>,
    /// Receipt identities for constant-size hot duplicate checks.
    receipt_operations: BTreeSet<OperationId>,
    /// Pinned decisions in recorded order.
    authorizations: Vec<ReplayRecord>,
    /// Recorded spend per tenant, in deterministic tenant order (larry#208).
    reserved: BTreeMap<TenantId, u64>,
    /// Reservations in recorded order.
    intents: Vec<EffectIntent>,
    /// The grant, presenter and request of each displayed effect (larry#477).
    presented: BTreeMap<OperationId, (Presentation, EffectRequest)>,
    /// Refusals of durably accepted commands, in recorded order (larry#371).
    refusals: Vec<(CommandId, CommandRefusal)>,
}

/// The deterministic fold implementation of [`ProjectionBackend`].
pub struct FoldProjection {
    /// One row per run in `RunId` order, bounded to `capacity` rows.
    view: RecordProjection<Fact, RunFold>,
    /// Maximum number of tracked run views.
    capacity: usize,
}

/// Shows every row and the whole history: the view's own text names only how many rows it holds.
impl fmt::Debug for FoldProjection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("FoldProjection")
            .field("runs", &self.runs().collect::<BTreeMap<_, _>>())
            .field("history", self.view.fold())
            .field("applied", &self.view.applied())
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

impl Default for FoldProjection {
    fn default() -> Self {
        Self::new(crate::runtime::MAX_TRACKED_RUNS)
    }
}

impl FoldProjection {
    /// An empty view bounded to `capacity` runs.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            view: RecordProjection::empty(RunFold::default(), capacity),
            capacity,
        }
    }

    /// The per-run view, if the run is tracked.
    #[must_use]
    pub fn run(&self, run: RunId) -> Option<&RunView> {
        self.view.row(&run)
    }

    /// Every tracked run, in `RunId` order.
    pub fn runs(&self) -> impl Iterator<Item = (&RunId, &RunView)> {
        self.view.rows()
    }

    /// Why a durably accepted command never ran, in recorded order.
    ///
    /// The report a caller reads dies with the process; this fact is folded
    /// from the journal, so a restart answers the same question (larry#371).
    #[must_use]
    pub fn refusals(&self) -> &[(CommandId, CommandRefusal)] {
        &self.view.fold().refusals
    }
}

/// What the view's refusal is to the runtime.
fn refusal(cause: ProjectionError<RuntimeError>) -> RuntimeError {
    match cause {
        ProjectionError::Fold(refusal) => refusal,
        ProjectionError::RowLimit { limit } => RuntimeError::RunLimitReached { capacity: limit },
        ProjectionError::Journal(_)
        | ProjectionError::Diverged { .. }
        | ProjectionError::Poisoned
        | _ => RuntimeError::ViewStopped,
    }
}

impl RunFold {
    /// The intent the fact's own run reserved `operation` under.
    fn reservation(
        &self,
        fact: &Fact,
        operation: OperationId,
    ) -> Result<EffectIntent, RuntimeError> {
        match self.operation_runs.get(&operation) {
            Some(&(run, intent)) if run == fact.run => Ok(intent),
            _ => Err(RuntimeError::ForgedRecord {
                run: fact.run,
                claim: "an effect the run never reserved",
            }),
        }
    }

    /// Re-derives a transition from the pure algebra rather than trusting the
    /// recorded target, and from the state the run is folded to rather than the
    /// one the record claims (larry#486).
    fn check_transition(
        fact: &Fact,
        moved: &TransitionPayload,
        view: &RunView,
    ) -> Result<(), RuntimeError> {
        let rederived = transition(moved.from, moved.event)?;
        for (recorded, rederived) in [(moved.to, rederived), (moved.from, view.state)] {
            if recorded != rederived {
                return Err(RuntimeError::FoldDivergence {
                    run: fact.run,
                    recorded,
                    rederived,
                });
            }
        }
        Ok(())
    }

    /// Holds an outcome to an effect this run reserved, under the intent it
    /// reserved, and not yet closed (larry#486).
    fn check_outcome(&self, fact: &Fact, observed: &OutcomePayload) -> Result<(), RuntimeError> {
        let operation = observed.outcome.operation();
        let reserved = self.reservation(fact, operation)?;
        fact.claim(
            observed.intent == reserved,
            "an outcome under another intent than the reserved one",
        )?;
        fact.claim(
            !self.receipt_operations.contains(&operation),
            "an outcome after the effect's receipt",
        )
    }

    /// Holds a receipt to an effect this run reserved, this run and tenant, and
    /// the disposition the recorded outcome resolves to (larry#486).
    fn check_receipt(
        &self,
        fact: &Fact,
        receipt: &TerminalReceipt,
        view: &RunView,
    ) -> Result<(), RuntimeError> {
        let operation = receipt.operation();
        if self.receipt_operations.contains(&operation) {
            return Err(RuntimeError::ReceiptAlreadyPublished { operation });
        }
        fact.claim(receipt.run() == fact.run, "a receipt naming another run")?;
        fact.claim(
            receipt.tenant() == fact.tenant,
            "a receipt naming another tenant",
        )?;
        let reserved = self.reservation(fact, operation)?;
        let resolved = match view.effects.get(&operation) {
            Some(&EffectPhase::Observed { outcome }) => {
                terminal_disposition(outcome, reserved.strategy())
            }
            _ => None,
        };
        fact.claim(
            resolved == Some(receipt.disposition()),
            "a receipt its recorded outcome does not resolve to",
        )
    }

    /// Folds one reservation the rules took.
    fn reserve(&mut self, fact: &Fact, record: &JournaledIntent, view: &mut RunView) {
        let intent = record.body.intent;
        let operation = intent.operation();
        let request = &record.body.authorization.pinned.request;
        view.effects.insert(operation, EffectPhase::Reserved);
        self.operation_runs.insert(operation, (fact.run, intent));
        // The cost is charged to the tenant the recorded event named, never to
        // the tenant the intent declared (D42, larry#208).
        let spent = self.reserved.entry(fact.tenant).or_insert(0);
        *spent = spent.saturating_add(request.cost());
        if let Some(ref shown) = record.presentation {
            self.presented
                .insert(operation, (shown.clone(), request.clone()));
        }
        self.authorizations.push(record.body.authorization.clone());
        self.intents.push(intent);
    }
}

impl RecordFold<Fact> for RunFold {
    type Key = RunId;
    type Row = RunView;
    type Error = RuntimeError;

    fn route(&self, fact: &Fact) -> Option<RunId> {
        Some(fact.run)
    }

    fn check(&self, fact: &Fact, row: Option<&RunView>) -> Result<(), RuntimeError> {
        let Some(view) = row else {
            return Err(RuntimeError::RunNotTracked { run: fact.run });
        };
        match fact.body {
            Body::Accepted(ref accepted) => {
                fact.claim(accepted.run == fact.run, "an acceptance naming another run")?
            }
            Body::Moved(ref moved) => Self::check_transition(fact, moved, view)?,
            Body::Reserved(ref record) => {
                let intent = record.body.intent;
                let operation = intent.operation();
                if self.operation_runs.contains_key(&operation) {
                    return Err(RuntimeError::DuplicateOperation { operation });
                }
                fact.claim(intent.run() == fact.run, "a reservation naming another run")?;
            }
            Body::Observed(ref observed) => self.check_outcome(fact, observed)?,
            Body::Closed(ref closed) => self.check_receipt(fact, &closed.receipt, view)?,
            Body::Refused(ref refused) => {
                fact.claim(refused.run == fact.run, "a refusal naming another run")?;
            }
        }
        // A run's tenant is the one its earliest recorded event carried. A
        // later event naming another tenant is a forged or corrupted journal,
        // so it is refused rather than either answer kept: first-wins would
        // silently restore a run under one tenant while its later facts claim
        // another (D42, larry#208).
        let expected = match view.tenant {
            Some(recorded) => recorded,
            None => fact.tenant,
        };
        if expected != fact.tenant {
            return Err(RuntimeError::RunTenantMismatch {
                run: fact.run,
                expected,
                got: fact.tenant,
            });
        }
        Ok(())
    }

    /// Runs only after [`check`](RecordFold::check) took the fact, so it refuses nothing the
    /// journal could hold.
    fn apply(
        &mut self,
        entry: &RecordEntry<Fact>,
        row: Option<&mut RunView>,
    ) -> Result<(), RuntimeError> {
        let fact = entry.record();
        let Some(view) = row else {
            return Err(RuntimeError::RunNotTracked { run: fact.run });
        };
        view.tenant = Some(fact.tenant);
        view.last_sequence = Some(fact.sequence);
        match fact.body {
            Body::Accepted(_) => view.commands = view.commands.saturating_add(1),
            Body::Moved(ref moved) => view.state = moved.to,
            Body::Reserved(ref record) => self.reserve(fact, record, view),
            Body::Observed(ref observed) => {
                let (operation, outcome) = (observed.outcome.operation(), observed.outcome);
                // The attempt number travels with the outcome, so the count a restart
                // spends is a fold over recorded facts, never live state (larry#182).
                view.dispatches
                    .entry(operation)
                    .and_modify(|spent| *spent = (*spent).max(observed.dispatches))
                    .or_insert(observed.dispatches);
                view.effects
                    .insert(operation, EffectPhase::Observed { outcome });
            }
            Body::Closed(ref closed) => {
                let (operation, disposition) =
                    (closed.receipt.operation(), closed.receipt.disposition());
                view.effects
                    .insert(operation, EffectPhase::Reconciled { disposition });
                self.receipt_operations.insert(operation);
                self.receipts.push(closed.receipt);
            }
            // Nothing about the run changed; the fact says why the command never
            // ran, and a restart reads it from the journal (larry#371).
            Body::Refused(ref refused) => self.refusals.push((refused.command, refused.reason)),
        }
        Ok(())
    }
}

impl ProjectionBackend for FoldProjection {
    fn with_capacity(capacity: usize) -> Self {
        Self::new(capacity)
    }

    fn rebuild(&mut self, journal: &Journal) -> Result<(), RuntimeError> {
        // Retired runs keep no entries and no view; what they spent stays
        // reserved (larry#489).
        let fold = RunFold {
            reserved: journal
                .retired()
                .spent()
                .iter()
                .map(|(tenant, spent)| (*tenant, *spent))
                .collect(),
            ..RunFold::default()
        };
        let mut fresh = Self {
            view: RecordProjection::empty(fold, self.capacity),
            capacity: self.capacity,
        };
        for entry in journal.entries() {
            if let JournalEntry::Event(ref event) = *entry {
                fresh.apply(event)?;
            }
        }
        *self = fresh;
        Ok(())
    }

    fn admit(&self, event: &Event) -> Result<(), RuntimeError> {
        self.view.admit(&Fact::read(event)?).map_err(refusal)
    }

    fn apply(&mut self, event: &Event) -> Result<(), RuntimeError> {
        let fact = Fact::read(event)?;
        // A refusal met inside the fold stops the view for every tenant (larry#329), so the
        // rules judge the fact first and a refused one leaves the view as it was.
        self.view.admit(&fact).map_err(refusal)?;
        // The view numbers the facts it folds. The journal's own numbers also count the
        // commands between them, which are no facts about a run.
        let next = match self.view.applied() {
            Some(last) => last.saturating_add(1),
            None => 1,
        };
        self.view
            .fold_one(&RecordEntry::staged(next, fact))
            .map_err(refusal)
    }

    fn run_state(&self, run: RunId) -> Option<RunState> {
        self.run(run).map(RunView::state)
    }

    fn run_tenant(&self, run: RunId) -> Option<TenantId> {
        self.run(run).and_then(RunView::tenant)
    }

    fn run_count(&self) -> usize {
        // A map's iterator knows its length, so this walks nothing.
        self.view.rows().size_hint().0
    }

    fn effect_phase(&self, operation: OperationId) -> Option<EffectPhase> {
        self.effect_run(operation)
            .and_then(|run| self.run(run))
            .and_then(|view| view.effects.get(&operation).copied())
    }

    fn effect_run(&self, operation: OperationId) -> Option<RunId> {
        self.view
            .fold()
            .operation_runs
            .get(&operation)
            .map(|&(run, _)| run)
    }

    fn dispatches(&self, operation: OperationId) -> u8 {
        match self
            .effect_run(operation)
            .and_then(|run| self.run(run))
            .and_then(|view| view.dispatches(operation))
        {
            Some(spent) => spent,
            // The journal proves no dispatch, so it cannot prove fewer than the
            // whole budget was spent (larry#182): fail closed, never recharge.
            None => crate::contracts::effect::MAX_EFFECT_ATTEMPTS,
        }
    }

    fn effect_count(&self, run: RunId) -> usize {
        // A run the projection never saw has opened no effects.
        match self.run(run) {
            Some(view) => view.effects.len(),
            None => 0,
        }
    }

    fn receipts(&self) -> &[TerminalReceipt] {
        &self.view.fold().receipts
    }

    fn has_receipt(&self, operation: OperationId) -> bool {
        self.view.fold().receipt_operations.contains(&operation)
    }

    fn has_run_receipt(&self, run: RunId) -> bool {
        // Only a receipt's own record makes a phase `Reconciled`.
        self.run(run).is_some_and(|view| {
            view.effects
                .values()
                .any(|phase| matches!(phase, EffectPhase::Reconciled { .. }))
        })
    }

    fn authorizations(&self) -> &[ReplayRecord] {
        &self.view.fold().authorizations
    }

    fn reserved_by_tenant(&self) -> BTreeMap<TenantId, u64> {
        self.view.fold().reserved.clone()
    }

    fn intents(&self) -> &[EffectIntent] {
        &self.view.fold().intents
    }

    fn presented(&self, operation: OperationId) -> Option<(&Grant, WorkerId, &EffectRequest)> {
        self.view
            .fold()
            .presented
            .get(&operation)
            .map(|held| (&held.0.grant, held.0.holder, &held.1))
    }

    fn run_ids(&self) -> Vec<RunId> {
        self.runs().map(|(run, _)| *run).collect()
    }
}

/// Resolves an observed outcome against its declared strategy, refusing to
/// terminate an effect whose strategy leaves the unknown open (R72, E56).
///
/// # Errors
///
/// Returns [`RuntimeError::UnresolvableOutcome`] when the strategy requires
/// status query or bounded retry before any disposition may be recorded.
pub fn resolve(
    intent: &EffectIntent,
    outcome: EffectOutcome,
) -> Result<TerminalDisposition, RuntimeError> {
    terminal_disposition(outcome, intent.strategy()).ok_or(RuntimeError::UnresolvableOutcome {
        operation: intent.operation(),
    })
}

/// Re-derives every authorization the journal recorded and reports each
/// finding (R71, E55).
///
/// The returned report's `is_bit_identical` is the direct answer to "does
/// this journal replay identically?": it is `true` only when every decision
/// re-derived from its own pinned inputs equals the decision that was
/// recorded at the time.
#[must_use]
pub fn replay_authorizations(
    projection: &impl ProjectionBackend,
) -> crate::contracts::replay::ReplayReport {
    crate::contracts::replay::replay_log(projection.authorizations())
}
