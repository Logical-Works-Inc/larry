//! The Larry runtime: the lowest invariant, made executable.
//!
//! `larry-contracts` defines the typed command/event/effect algebra and the run-state model
//! (spec C02); this crate drives it: the deterministic tick, the bounded journal, the admission
//! and authorization gate, the effect lifecycle and replay. Three invariants, each falsifiable:
//!
//! 1. **The journal is authoritative (D04).** State is a fold over recorded facts;
//!    [`runtime::replay`] rebuilds a projection from a journal alone.
//! 2. **No dispatch without a durable intent and a recorded authorization.** The intent is
//!    journaled before the owner is called, with its pinned authorization inputs, so a crash in
//!    the dispatch window leaves the effect *reserved* ("may have happened").
//! 3. **Replay is bit-identical (R71, E55).** [`projection::replay_authorizations`] re-derives
//!    each decision from its recorded snapshots and reports divergence explicitly.
//!
//! Freshness is not reproducibility (R87, D48, E71): [`gate`] is the pure, replayable half;
//! [`RevocationFence`] is the live half (security epoch, withdrawn operations, offline exposure
//! bound), consulted where an effect reaches its owner. A stale epoch, a named revocation or a
//! spent offline allowance refuses the reach and leaves the effect open.
//!
//! No canonical owner is integrated: [`owner::EffectOwner`] has only the doubles in
//! `owner::fixture` (tests or the `fixture` feature), and nothing contacts a network.
//! [`journal::Journal::open`] is a bounded `RecordJournal` file that survives kill -9 (larry#75);
//! [`journal::Journal::new`] is memory-only. The tick reads one `Clock` sample (E30, larry#74).
//!
//! The runtime: one deterministic tick, one authoritative journal.
//!
//! The tick is a fixed sequence of stages, in this order:
//!
//! 1. **sample**: read the observed instant once; every authorization in the tick uses it (E30);
//! 2. **admit**: take each journaled, unreduced command, record its acceptance, drive the
//!    run-state algebra, then gate, reserve, dispatch and record the outcome;
//! 3. **reconcile**: for every effect still `Reserved` in the journal, ask its owner what
//!    happened (a resumed run and an ambiguous outcome both land here);
//! 4. **cancel**: complete a cancellation only once every owned effect has stopped or reconciled.
//!
//! Every stage is bounded by an explicit constant, every collection is a `BTreeMap` or an
//! insertion-ordered `Vec`, and only stage 1 consults the clock.
//!
//! # The one way in
//!
//! A command enters through [`Runtime::submit_protocol`]: it negotiates, meets the payload
//! ceiling and its tenant's share, and is journaled before the caller is answered. No
//! unjournaled queue sits beside that door (larry#485, ADR 0184).
//!
//! # The one place the fence is enforced
//!
//! Stage 2 reserves, then reaches the owner; the reach is the only way anything leaves this
//! process. A first dispatch and a retry both go through `Runtime::reach_owner`, the single
//! enforcement point of the freshness fence (R87, D48, E71). It gates mutating reaches only: a
//! status query resolves an effect dispatched before revocation landed. A refused reach calls
//! no owner, records no outcome and publishes no receipt, so the effect stays visibly open.
//! The journal cannot tell a refused first dispatch from a crash in the dispatch window; the
//! live table can (`LiveEffect::sent` stays false), so an endpoint's answer resolves only an
//! effect this runtime sent.

#![forbid(unsafe_code)]

pub mod consumer;
pub mod error;
pub mod gate;
pub mod journal;
pub mod owner;
pub mod payload;
pub mod projection;
pub mod protocol;

mod fence;

pub use fence::{FenceError, FenceRefusal, RevocationFence};
pub use instant::live_clock;

mod bounds;
mod report;

pub(crate) use bounds::{
    DEFAULT_ADMISSION_LEASE, DEFAULT_JOURNAL_BYTES, DEFAULT_QUESTION_HORIZON, MAX_ADMISSION_LEASE,
    MAX_DISPLAY_GRANTS, MAX_EFFECTS_PER_RUN, MAX_JOURNAL_BYTES, MAX_JOURNAL_CAPACITY,
    MAX_JOURNAL_ENTRIES, MAX_PENDING_QUESTIONS, MAX_QUESTION_HORIZON, MAX_RUN_CAPACITY,
    MAX_RUNS_PER_TICK, MAX_SKEW_BOUND, MAX_TENANTS, MAX_TRACKED_RUNS,
};
pub use bounds::{MAX_OFFLINE_DISPATCHES, MAX_READY_WORK};
pub use report::{TickItem, TickReport};

mod admission;
mod approval;
mod boundary;
mod display;
mod ingress;
pub(crate) mod instant;
mod live;
mod reach;
mod reconcile;
mod retire;
mod retry;
mod settings;
pub(crate) mod workspace;
mod writers;

pub use settings::RuntimeSettings;

use admission::Admitted;
use instant::sample;
use live::{LiveEffect, OwnerReach, RunLive};

pub use approval::{Answer, Decision, Question, QuestionError, Subject};
pub use display::DisplayedEffect;
pub use ingress::Admission;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::SystemTime;

use lgwks_runtime::kernel::clock::Clock;

use crate::contracts::effect::{
    EffectIntent, EffectOutcome, ReconciliationStrategy, TerminalDisposition,
};
use crate::contracts::event::EventKind;
use crate::contracts::ids::{OperationId, RunId, TenantId};
use crate::contracts::replay::ValiditySnapshot;
use crate::contracts::state::{RunState, TransitionEvent};

use crate::runtime::error::RuntimeError;
use crate::runtime::journal::{Journal, JournalEntry};
use crate::runtime::owner::EffectOwner;
use crate::runtime::payload::OutcomePayload;
use crate::runtime::projection::{EffectPhase, ProjectionBackend};
use crate::runtime::protocol::Principals;

/// The Larry runtime.
#[derive(Debug)]
pub struct Runtime<P, O> {
    /// Authoritative append-only history.
    journal: Journal,
    /// Discardable deterministic fold of the history.
    projection: P,
    /// Injected boundary for external effects.
    owner: O,
    /// Injected source of tick time: the estate's declared clock, read as elapsed time since
    /// the Unix epoch (larry#74).
    clock: Clock,
    /// Current authority check for mutating reaches.
    fence: RevocationFence,
    /// Durably admitted commands not yet reduced, in journal order (E28).
    admitted: VecDeque<Admitted>,
    /// The journal's questions and their answers (E30).
    questions: approval::Book,
    /// Host-supplied snapshots and resource bounds.
    settings: RuntimeSettings,
    /// Budget not yet reserved by recorded intents, one counter per tenant
    /// that still holds a tracked run and has reserved an effect (larry#208).
    ///
    /// A counter is written when one of the tenant's runs reserves an effect
    /// and leaves with its last tracked run, so the map stays bounded by the
    /// run table and not by tenants ever seen (larry#864). What a retired
    /// tenant's runs spent stays in the journal's retired store, and
    /// [`Runtime::remaining_budget`] reads the remainder from it, so no budget
    /// returns (larry#489).
    budgets: BTreeMap<TenantId, u64>,
    /// Tenant ownership of tracked runs.
    runs: BTreeMap<RunId, RunLive>,
    /// Count of tracked runs per tenant for bounded-capacity admission.
    run_counts: BTreeMap<TenantId, usize>,
    /// Runs that requested cancellation and still need a completion check.
    cancelling: BTreeSet<RunId>,
    /// A witness for each effect not closed for good, in operation identity
    /// order (larry#809).
    live: BTreeMap<OperationId, LiveEffect>,
    /// Monotonic logical tick number.
    tick_count: u64,
    /// The proofs a principal must carry, and whether their issuer is out
    /// (larry#488).
    principals: Principals,
}

impl<P, O> Runtime<P, O>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    /// A runtime with an empty journal and empty projection.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::BadSetting`] when any bound is zero or out of range
    /// (larry#212), and [`RuntimeError::JournalFull`] when the journal entry
    /// ceiling is zero.
    pub fn new(settings: RuntimeSettings, owner: O, clock: Clock) -> Result<Self, RuntimeError> {
        let settings = settings.pinned();
        settings.validate()?;
        // The projection is built at the configured capacity, never its own
        // default: the run table refuses past `run_capacity`, so a projection
        // bounded below it would refuse a run the runtime already tracks
        // (larry#212).
        let projection = P::with_capacity(settings.run_capacity);
        let journal = Journal::new(settings.journal_capacity)?.within(settings.journal_bytes)?;
        let fence = RevocationFence::new(settings.security_epoch, settings.offline_dispatch_bound)?;
        Ok(Self {
            journal,
            projection,
            owner,
            clock,
            fence,
            admitted: VecDeque::new(),
            questions: approval::Book::default(),
            settings,
            budgets: BTreeMap::new(),
            runs: BTreeMap::new(),
            cancelling: BTreeSet::new(),
            run_counts: BTreeMap::new(),
            live: BTreeMap::new(),
            tick_count: 0,
            principals: Principals::default(),
        })
    }

    /// The authoritative journal.
    #[must_use]
    pub const fn journal(&self) -> &Journal {
        &self.journal
    }

    /// The authoritative journal for mutation. Reads extend the tenant
    /// catch-up index to the head first; appends never hash it (larry#215).
    pub(crate) fn journal_mut(&mut self) -> &mut Journal {
        &mut self.journal
    }

    /// The current projection.
    #[must_use]
    pub const fn projection(&self) -> &P {
        &self.projection
    }

    /// Where `tenant`'s `run` stands: from the view while the runtime tracks
    /// it, and from the retired store once it left (larry#786). `None` is a run
    /// this runtime holds nothing of.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::RunTenantMismatch`] for another tenant's run, and
    /// [`RuntimeError::RetiredStore`] when the store cannot be read, which is
    /// never answered as an unknown run.
    pub fn status(&self, tenant: TenantId, run: RunId) -> Result<Option<RunState>, RuntimeError> {
        self.ensure_run_tenant(run, tenant)?;
        Ok(match self.projection.run_state(run) {
            Some(state) => Some(state),
            None => self.journal.retired().run(run)?.map(|sealed| sealed.state),
        })
    }

    /// The owner boundary, for assertions in tests.
    #[must_use]
    pub const fn owner(&self) -> &O {
        &self.owner
    }

    /// The live dispatch fence (R87, D48).
    #[must_use]
    pub const fn fence(&self) -> &RevocationFence {
        &self.fence
    }

    /// The configuration this runtime was built with, for the host that built
    /// it: its lease, its protocol range and every bound it enforces.
    #[must_use]
    pub const fn settings(&self) -> &RuntimeSettings {
        &self.settings
    }

    /// The fence, mutably, for the authority layer that owns it.
    ///
    /// This is the host's control surface — withdraw an operation, advance
    /// the epoch, re-authenticate against the authority source. The runtime
    /// only ever *reads* the fence: withdrawal and freshness are not
    /// decisions it is entitled to make about itself, and the two mutating
    /// operations the runtime performs on a reach are crate-internal.
    pub const fn fence_mut(&mut self) -> &mut RevocationFence {
        &mut self.fence
    }

    /// Starts a new admission lease at the clock's reading and returns the instant it ends: one
    /// configured lease past now, under the same skew allowance. The host calls it before each
    /// further effect it submits on a runtime that already admitted work, so an effect is judged
    /// from when it is asked for and a long earlier effect never leaves it expired (larry#768).
    /// An effect already admitted keeps the lease it was judged under.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::ClockOutOfRange`] when the platform cannot hold the reading or the sum.
    pub fn renew_validity(&mut self) -> Result<SystemTime, RuntimeError> {
        let at = sample(&self.clock)?;
        let until =
            at.checked_add(self.settings.lease)
                .ok_or_else(|| RuntimeError::ClockOutOfRange {
                    elapsed: self.clock.now(),
                })?;
        self.settings.validity = ValiditySnapshot::with_skew(until, self.settings.skew_bound);
        Ok(until)
    }

    /// Consumes the runtime and returns its journal.
    ///
    /// The journal is the whole state, so holding it is holding the runtime.
    /// A journal from [`Journal::open`] keeps its file and anything staged
    /// since the last tick; `Journal::sync` puts that in the file
    /// (larry#75). A memory-only journal moves between two in-memory values
    /// and claims nothing about surviving a process.
    #[must_use]
    pub fn into_journal(self) -> Journal {
        self.journal
    }

    /// How many ticks have run.
    #[must_use]
    pub const fn tick_count(&self) -> u64 {
        self.tick_count
    }

    /// The budget `tenant` still has unreserved (larry#208).
    ///
    /// A tenant with no live counter reads its initial budget less what its
    /// retired runs spent, which the journal's retired store keeps, so a
    /// returning tenant pays for what it spent before and no budget returns
    /// (larry#489, larry#864). No counter is invented for it.
    #[must_use]
    pub fn remaining_budget(&self, tenant: TenantId) -> u64 {
        match self.budgets.get(&tenant) {
            Some(&budget) => budget,
            None => self.retired_remainder(tenant),
        }
    }

    /// The remainder a tenant with no live counter reads: its initial budget
    /// less what its retired runs spent, which the journal's retired store
    /// keeps across the retirement (larry#489).
    fn retired_remainder(&self, tenant: TenantId) -> u64 {
        // A tenant the retired store never recorded spent nothing: the absence
        // is the fact, not a missing value to substitute.
        let spent = match self.journal.retired().spent().get(&tenant) {
            Some(&spent) => spent,
            None => 0,
        };
        self.settings.initial_budget.saturating_sub(spent)
    }

    /// Runs one bounded, deterministic tick.
    ///
    /// Each command's, effect's or run's typed refusal is recorded in the
    /// report and the tick goes on; only a journal refusal or a clock that
    /// cannot be placed ends it (larry#329). Then the journal's sync refusal is
    /// returned (larry#75).
    pub fn tick(&mut self) -> Result<TickReport, RuntimeError> {
        // The tick counter advances before any stage runs, so the stages agree
        // on which tick they are in and the reconciliation gate below can
        // compare against it.
        self.tick_count = self.tick_count.saturating_add(1);
        let staged = self.stages();
        // Whatever the stages recorded is a fact, refused stage or not, so it
        // reaches the file before the tick returns: one sync per tick plus one
        // per owner reach, never one per entry (group commit, larry#75).
        let synced = self.journal.sync();
        let report = staged?;
        synced?;
        Ok(report)
    }

    /// The tick's three stages, in order.
    ///
    /// Each stage records one item's refusal in `report` and goes on with the
    /// next item; a journal or clock refusal ends the tick here (larry#329).
    fn stages(&mut self) -> Result<TickReport, RuntimeError> {
        let at = sample(&self.clock)?;
        let mut report = TickReport::default();
        // Room is made before admission, never in the middle of a run's own
        // records (larry#489).
        self.retire_if_due()?;
        self.promote_admitted(at, &mut report)?;
        self.pump_reconciliation(at, &mut report)?;
        self.pump_cancellation(&mut report)?;
        Ok(report)
    }

    /// Records one item's refusal in the report, or ends the tick when the
    /// refusal is the journal's or the clock's own (larry#329).
    pub(super) fn refuse(
        &self,
        report: &mut TickReport,
        item: TickItem,
        error: RuntimeError,
    ) -> Result<(), RuntimeError> {
        if error.ends_the_tick() {
            return Err(error);
        }
        report.refused.push((item, error));
        Ok(())
    }

    // ── stage 2: admit, gate, reserve, dispatch, observe ────────────────────

    // `promote_admitted` and `admit_work` live in `admission`, the module that
    // owns command admission, and record one command's refusal in the report
    // without ending the tick (larry#329).

    /// Records an observed outcome and, when it may terminate the effect,
    /// publishes the disposition.
    ///
    /// `sent` is the caller's answer to "may this effect have reached its
    /// owner" — the witness the journal cannot carry. An outcome observed for
    /// an effect that was never sent is recorded, because the owner did report
    /// it, but it resolves nothing: an endpoint's answer is evidence about an
    /// effect this runtime dispatched, and no answer about an effect whose
    /// only reach was refused can be evidence that the effect happened. The
    /// effect therefore stays visibly open rather than being handed a
    /// disposition it never earned (D42, R88).
    fn settle(
        &mut self,
        run: RunId,
        intent: EffectIntent,
        outcome: EffectOutcome,
        sent: bool,
        report: &mut TickReport,
    ) -> Result<(), RuntimeError> {
        // The dispatch count the reach leaves in the live table is recorded with
        // the outcome, so the budget a restart spends is a fold over the journal
        // rather than live state (larry#182).
        let dispatches = match self.live.get(&intent.operation()) {
            Some(live) => live.dispatches,
            None => 0,
        };
        self.record_outcome(run, intent, outcome, dispatches)?;
        if !sent {
            return Ok(());
        }
        let Ok(disposition) = crate::runtime::projection::resolve(&intent, outcome) else {
            // Left open on purpose: the strategy requires a status query or a
            // bounded retry, and the effect stays in `Reconciling` (R72, E56).
            return Ok(());
        };
        // A cancelling run still records what its in-flight effects did — the
        // evidence is retained — but it may not walk on to `Completed`.
        // Cancellation drains owned work; it does not become a success.
        let cancelling = self.projection.run_state(run) == Some(RunState::Cancelling);
        match disposition {
            TerminalDisposition::Succeeded | TerminalDisposition::Compensated => {
                if cancelling {
                    self.publish_receipt(run, intent, disposition, report)?;
                    return Ok(());
                }
                self.advance(run, TransitionEvent::VerificationPassed)?;
                self.advance(run, TransitionEvent::EnterFinalizing)?;
                self.publish_receipt(run, intent, disposition, report)?;
                self.advance(run, TransitionEvent::Complete)?;
            }
            TerminalDisposition::Failed => {
                self.publish_receipt(run, intent, disposition, report)?;
                self.advance(run, TransitionEvent::Fail)?;
            }
            TerminalDisposition::UnknownPermanent => {
                self.publish_receipt(run, intent, disposition, report)?;
                self.advance(run, TransitionEvent::ObserveUnknownOutcome)?;
            }
        }
        Ok(())
    }
}

/// Rebuilds a projection purely from a journal (D04).
///
/// This is the whole recovery story in this slice: state is a fold over
/// recorded facts, so restoring it is `rebuild` and nothing else. No live
/// runtime state is consulted.
///
/// # Errors
///
/// Returns [`RuntimeError::Codec`] for an undecodable payload and
/// [`RuntimeError::FoldDivergence`] when a recorded transition disagrees with
/// the pure algebra.
pub fn replay<P: ProjectionBackend>(
    projection: &mut P,
    journal: &Journal,
) -> Result<(), RuntimeError> {
    projection.rebuild(journal)
}

/// How many `Unknown` outcomes the journal records for each operation.
///
/// An `Unknown` record is one reconciliation pass already spent, so `restore`
/// reads the reconciliation budget from these rather than resetting it: a
/// strategy that can neither query nor retry would otherwise append another
/// whole budget of them after every restart (larry#332).
///
/// # Errors
///
/// [`RuntimeError::Codec`] for an outcome record that does not decode.
fn recorded_unknowns(journal: &Journal) -> Result<BTreeMap<OperationId, u8>, RuntimeError> {
    let mut unknowns: BTreeMap<OperationId, u8> = BTreeMap::new();
    for entry in journal.entries() {
        if let JournalEntry::Event(ref event) = *entry
            && event.kind() == EventKind::EffectOutcomeRecorded
        {
            let payload: OutcomePayload = lgwks_std::json::from_slice(event.payload())?;
            if matches!(payload.outcome, EffectOutcome::Unknown { .. }) {
                let spent = unknowns.entry(payload.outcome.operation()).or_insert(0_u8);
                *spent = spent.saturating_add(1);
            }
        }
    }
    Ok(unknowns)
}

/// Whether the fold records `operation` as closed for good.
fn closed<P: ProjectionBackend>(projection: &P, operation: OperationId) -> bool {
    matches!(
        projection.effect_phase(operation),
        Some(EffectPhase::Reconciled { disposition }) if live::closes(disposition)
    )
}

/// The runtime indexes rebuilt from a journal's projection.
type RestoredRunTables = (
    BTreeMap<RunId, RunLive>,
    BTreeMap<TenantId, usize>,
    BTreeSet<RunId>,
);

/// Rebuilds tracked-run, per-tenant-count and cancellation indexes from a fold.
fn restored_run_tables<P: ProjectionBackend>(
    projection: &P,
) -> Result<RestoredRunTables, RuntimeError> {
    let mut runs = BTreeMap::new();
    let mut counts: BTreeMap<TenantId, usize> = BTreeMap::new();
    for run in projection.run_ids() {
        let tenant = projection
            .run_tenant(run)
            .ok_or(RuntimeError::RunNotTracked { run })?;
        runs.insert(run, RunLive { tenant });
        let count = counts.entry(tenant).or_insert(0);
        *count = count.saturating_add(1);
    }
    let cancelling = runs
        .keys()
        .filter(|run| projection.run_state(**run) == Some(RunState::Cancelling))
        .copied()
        .collect();
    Ok((runs, counts, cancelling))
}

/// Restores a runtime from a recorded journal, consulting no live state.
///
/// The projection is rebuilt by folding, and the live effect table is rebuilt from the
/// recorded intents of the effects the journal does not record as closed. Every effect left in
/// [`EffectPhase::Reserved`] is restored with its bounded retry budget already spent: the
/// journal proves it was reserved, not that it was never dispatched, so a crash consumes the
/// budget. Strategies that are not retry-based (status query, human, compensation) are
/// unaffected.
///
/// Each restored effect keeps the admission epoch its intent recorded, and the fence starts
/// from the host-supplied `settings.security_epoch` (the recovery contract D48). An effect
/// admitted below that epoch comes back already fenced, never re-dispatched on a decision that
/// no longer stands (E71).
///
/// # Errors
///
/// Returns [`RuntimeError::Codec`], [`RuntimeError::FoldDivergence`],
/// [`RuntimeError::ForgedRecord`], [`RuntimeError::ReceiptAlreadyPublished`] or
/// [`RuntimeError::ForgedAnswer`] from the rebuild, before the runtime exists,
/// [`RuntimeError::RunNotTracked`] for a run the projection tracks but
/// recorded no tenant for, and [`RuntimeError::JournalFull`] or
/// [`RuntimeError::JournalBytesFull`] for a history past either ceiling.
pub fn restore<P, O>(
    settings: RuntimeSettings,
    owner: O,
    clock: Clock,
    journal: Journal,
) -> Result<Runtime<P, O>, RuntimeError>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    // The recorded history is kept as it is; only the ceiling moves, so a
    // journal that filled up mid-effect can still record the reconciliation it
    // exists to perform.
    let settings = settings.pinned();
    settings.validate()?;
    let journal = journal
        .reopen(settings.journal_capacity)?
        .within(settings.journal_bytes)?;

    // The projection is rebuilt at the configured capacity, not `P::default()`:
    // a host set above 1,024 runs writes a journal its own default projection
    // could not reopen (larry#212).
    let mut projection = P::with_capacity(settings.run_capacity);
    replay(&mut projection, &journal)?;
    // Admitted commands the journal holds no acceptance for are pending again,
    // in journal order (E28): the record says so, never the dead process.
    let pending = admission::recover(&journal)?;
    // Questions and answers are commands, so the book is a fold over the
    // journal in order, never the dead process's memory (E30).
    let questions = approval::Book::rebuild(&journal)?;
    // The fence is live state the journal does not hold, so a runtime resuming
    // recorded history counts its whole offline allowance spent until the host
    // reaches the authority source (E71): neither a restart nor settings older
    // than the source can recharge or revive authority. An empty journal is
    // a first start, with nothing to resume and nothing spent.
    let (epoch, bound) = (settings.security_epoch, settings.offline_dispatch_bound);
    let fence = if journal.is_fresh() {
        RevocationFence::new(epoch, bound)?
    } else {
        RevocationFence::restored(epoch, bound)?
    };

    let mut live: BTreeMap<OperationId, LiveEffect> = BTreeMap::new();
    let leases = retry::leases(projection.authorizations());
    // The reconciliation budget is not journaled either (larry#332): every
    // `Unknown` record is one pass a strategy that can neither query nor retry
    // has already spent, so the fold counts them and a restart cannot buy
    // another budget of `Unknown` records.
    let unknowns = recorded_unknowns(&journal)?;
    // `cap::Auth` never serializes, so each recorded authorization is re-issued
    // a proof for only the lease left on the clock now (larry#77); an intent
    // with no recorded authorization holds none.
    let proofs: BTreeMap<OperationId, crate::runtime::gate::Proof> = projection
        .authorizations()
        .iter()
        .filter(|record| !closed(&projection, record.pinned.request.operation()))
        .map(|record| {
            let proof = crate::runtime::gate::Proof::issue(&record.pinned, &clock);
            (record.pinned.request.operation(), proof)
        })
        .collect();
    // An effect closed for good holds no live entry, so the table is the open
    // effects and not the history (larry#809).
    for intent in projection
        .intents()
        .iter()
        .filter(|intent| !closed(&projection, intent.operation()))
    {
        let (admitted_at, valid_until) = retry::leased(&leases, intent.operation());
        let proof = match proofs.get(&intent.operation()) {
            Some(proof) => proof.clone(),
            None => crate::runtime::gate::Proof::lapsed(),
        };
        let phase = projection.effect_phase(intent.operation());
        // The dispatch budget is a fold over the journal (larry#182): a
        // recorded outcome carries the attempt number it was observed at, so a
        // restart continues the count instead of recharging it. An effect the
        // journal leaves `Reserved` has no outcome record, and the journal
        // cannot prove it was never dispatched, so it restores with the whole
        // budget spent; one the journal never mentions at all also restores
        // with the whole budget spent, because nothing proves a lower count.
        let dispatches = match phase {
            Some(EffectPhase::Observed { outcome }) => {
                let recorded = projection.dispatches(intent.operation());
                // A retry may have reached the owner after the journal's last
                // outcome and before the crash that cut the process off. The
                // record cannot prove it did not, so an unresolved retry-safe
                // effect restores one attempt further along (larry#332).
                if intent.strategy() == ReconciliationStrategy::IdempotentRetrySafe
                    && crate::runtime::projection::resolve(intent, outcome).is_err()
                {
                    recorded.saturating_add(1).min(settings.max_effect_attempts)
                } else {
                    recorded
                }
            }
            Some(EffectPhase::Reconciled { .. }) => projection.dispatches(intent.operation()),
            Some(EffectPhase::Reserved) | None => settings.max_effect_attempts,
        };
        let reconciliations = match unknowns.get(&intent.operation()) {
            Some(&spent) => spent,
            None => 0,
        };
        live.insert(
            intent.operation(),
            LiveEffect {
                intent: *intent,
                proof,
                boundary: projection.presented(intent.operation()).map(
                    |(grant, holder, request)| {
                        boundary::Boundary::new(grant.clone(), holder, request.clone())
                    },
                ),
                // The journal proves the effect was reserved and cannot prove
                // it was never sent, so every restored effect counts as
                // possibly-sent — including one that merely read as `Reserved`
                // because a crash landed inside the dispatch window. The
                // alternative fails open, and the direction here is the same
                // one the dispatch budget below already takes.
                sent: true,
                // The journal keeps no key; the retry rule reads the one this
                // intent names at its recorded attempt (larry#197).
                dispatched: None,
                dispatches,
                reconciliations,
                // Zero, so a restored effect is reconcilable on the first tick
                // rather than waiting a tick for a dispatch that already
                // happened before the crash.
                dispatched_at_tick: 0,
                admitted_at,
                valid_until,
            },
        );
    }
    let (runs, run_counts, cancelling) = restored_run_tables(&projection)?;
    // One counter per tenant that still holds a tracked run (larry#208,
    // larry#864): every recorded intent's cost is spent from the tenant its own
    // event named, and the recorded spend includes what the tenant's retired
    // runs spent, so a live counter is the remainder it had before the restart.
    // A tenant the table no longer holds gets no counter and reads its retired
    // remainder, so a restore does not grow the map with tenants ever seen.
    let budgets: BTreeMap<TenantId, u64> = projection
        .reserved_by_tenant()
        .into_iter()
        .filter(|held| run_counts.contains_key(&held.0))
        .map(|(tenant, spent)| (tenant, settings.initial_budget.saturating_sub(spent)))
        .collect();

    Ok(Runtime {
        journal,
        projection,
        owner,
        clock,
        fence,
        admitted: pending,
        questions,
        budgets,
        settings,
        runs,
        run_counts,
        cancelling,
        live,
        tick_count: 0,
        principals: Principals::default(),
    })
}
