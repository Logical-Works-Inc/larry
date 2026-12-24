//! E28 (larry#100): an input is durable before it is acknowledged, and a
//! correction is promoted only at a safe boundary.
//!
//! [`Runtime::admit`] journals a command and syncs the journal's file before
//! it returns, so an acknowledgement a caller holds survives a kill -9. The
//! command is then *admitted* but not yet *accepted*: acceptance is the
//! `CommandAccepted` fact a tick records when it reduces the command, and the
//! admitted commands without it are the pending set. The set is kept in
//! journal order, bounded by `MAX_READY_WORK`, and a restore rebuilds it from
//! the journal alone, never from process memory. A retry of an acknowledged
//! command under its identity and content is `DuplicateReplay`; other content
//! under that identity is `ConflictingRetry`, refused with nothing written.
//!
//! A `Steer` is a correction. It is promoted (its `CommandAccepted` recorded)
//! only once every effect of its run has a definite disposition: succeeded,
//! failed or compensated. While an effect is reserved, observed but
//! unresolved, or permanently unknown, the correction stays pending, and later
//! commands of the same run wait behind it, so one run's commands are reduced
//! in the order they were acknowledged. Other runs pass it. No committed
//! effect is rewritten.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::SystemTime;

use crate::contracts::binding::{BindingError, BindingField};
use crate::contracts::command::{Command, CommandAcceptance, CommandKind};
use crate::contracts::event::EventKind;
use crate::contracts::ids::{CommandId, RunId, TenantId, WorkerId};
use crate::contracts::state::{RunState, TransitionEvent};

use super::instant::sample;
use super::live::LiveEffect;
use super::{DisplayedEffect, Runtime, TickItem, TickReport};
use crate::runtime::error::RuntimeError;
use crate::runtime::journal::{Journal, JournalEntry};
use crate::runtime::owner::EffectOwner;
use crate::runtime::payload::{
    CommandAcceptedPayload, CommandRefusal, CommandRefusedPayload, WorkProposal,
};
use crate::runtime::projection::ProjectionBackend;
use crate::runtime::{MAX_EFFECTS_PER_RUN, MAX_READY_WORK};

#[cfg(test)]
mod tests;

/// One durably admitted command not yet reduced, with the run it targets.
#[derive(Debug, Clone)]
pub(super) struct Admitted {
    /// The run the command's proposal names.
    run: RunId,
    /// The command as the journal holds it.
    command: Command,
    /// The display it was queued with, kept in memory only: a restore admits
    /// the command without one, and its reach then refuses a bound owner.
    display: Option<DisplayedEffect>,
    /// Whether the journal already holds its acceptance: a restore found the
    /// submission cut short before its intent, and it is reduced from there.
    accepted: bool,
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    #[test]
    fn restore_refuses_an_accepted_command_with_an_undecodable_payload() -> Result<(), RuntimeError>
    {
        let mut journal = Journal::new(4)?;
        let command = Command::new(
            crate::admitted::admitted(crate::contracts::ids::CommandId::from_bytes, [1; 16]),
            crate::admitted::admitted(TenantId::from_bytes, [2; 16]),
            Vec::new(),
            crate::contracts::command::CommandContent::new(
                CommandKind::Submit,
                Box::from(&b"not json"[..]),
            ),
        )?;
        journal.accept_command(command)?;
        assert!(matches!(
            recover(
                &journal,
                &crate::runtime::projection::FoldProjection::default()
            ),
            Err(RuntimeError::Codec(_))
        ));
        Ok(())
    }
}

/// One batch of admissions until its one sync returns (larry#817).
#[derive(Debug)]
pub(super) struct Staged {
    /// The pending set's length before the batch: a refused sync takes every
    /// later entry back out.
    before: usize,
    /// The batch's questions and answers, folded once the sync returns.
    questions: Vec<(Command, Option<WorkerId>)>,
}

/// The run `command` names: its question's or answer's (E30), or its
/// proposal's.
fn target(command: &Command) -> Result<RunId, RuntimeError> {
    if let Some(run) = super::approval::run_of(command) {
        return run;
    }
    let proposal: WorkProposal = lgwks_std::json::from_slice(command.content().payload())?;
    Ok(proposal.run())
}

/// Why a pending command holds the later commands of its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// A correction its run is not settled for (D25).
    Correction,
    /// Work whose question is pending (E30).
    Answer,
}

/// Whether a command of `kind` may pass a run held for an answer: the answer
/// itself, another question, or the stop control, which must stay real.
const fn passes_answer_hold(kind: CommandKind) -> bool {
    matches!(
        kind,
        CommandKind::Answer | CommandKind::Ask | CommandKind::Cancel
    )
}

/// The admitted commands `journal` leaves unreduced, in journal order: each one
/// with no `CommandAccepted` fact, and each submission cut short after it.
///
/// A submission is cut short when its run, as `projection` folds it, is still
/// on its way to a first effect and the journal holds neither the intent nor a
/// recorded refusal: a crash, or a full journal, stopped its reduction halfway.
/// The intent is synced before the owner is reached, so no owner ever saw it
/// (larry#1050). A run takes one submission, so only its first counts: a later
/// one was refused by the run's state and is never run by a restart.
///
/// # Errors
///
/// [`RuntimeError::Codec`] for an acceptance payload that does not decode.
pub(super) fn recover<P: ProjectionBackend>(
    journal: &Journal,
    projection: &P,
) -> Result<VecDeque<Admitted>, RuntimeError> {
    let mut accepted = BTreeSet::new();
    let mut submitted = Vec::new();
    let mut refused = BTreeSet::new();
    for entry in journal.entries() {
        let JournalEntry::Event(ref event) = *entry else {
            continue;
        };
        if event.kind() == EventKind::CommandAccepted {
            let payload: CommandAcceptedPayload = lgwks_std::json::from_slice(event.payload())?;
            accepted.insert(payload.command);
            if payload.kind == CommandKind::Submit {
                submitted.push((payload.run, payload.command));
            }
        } else if event.kind() == EventKind::CommandRefused {
            let payload: CommandRefusedPayload = lgwks_std::json::from_slice(event.payload())?;
            refused.insert(payload.command);
        }
    }
    let mut first = BTreeMap::new();
    for (run, command) in submitted {
        if !refused.contains(&command) && unreserved(projection, run) {
            first.entry(run).or_insert(command);
        }
    }
    let cut: BTreeSet<CommandId> = first.into_values().collect();
    let mut pending = VecDeque::new();
    for entry in journal.entries() {
        if let JournalEntry::Command(ref command) = *entry
            && (cut.contains(&command.id()) || !accepted.contains(&command.id()))
        {
            // Admission and the tick both decode the proposal before the
            // journal takes a command. An accepted command whose payload no
            // longer decodes is corrupt accepted history, not an absent
            // command: restore refuses the journal with the codec cause.
            let run = target(command)?;
            pending.push_back(Admitted {
                run,
                command: command.clone(),
                display: None,
                accepted: cut.contains(&command.id()),
            });
        }
    }
    Ok(pending)
}

/// Whether `run` is folded to a state on the way to its first reservation, and
/// holds no effect.
fn unreserved<P: ProjectionBackend>(projection: &P, run: RunId) -> bool {
    projection.effect_count(run) == 0
        && matches!(
            projection.run_state(run),
            Some(RunState::Draft | RunState::Admitted | RunState::Running | RunState::Reconciling)
        )
}

impl<P, O> Runtime<P, O>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    /// Durably admits `command` and acknowledges it (E28).
    ///
    /// The command is journaled and the journal's file synced before this
    /// returns, so the acknowledgement survives a kill -9; a tick reduces it
    /// later, in journal order. Nothing in memory holds the command until the
    /// sync returns: the pending queue and the question book are filled only
    /// after it, so a caller that receives `Err` from the sync has had neither
    /// moved (larry#182). A `display` is checked against the command here and
    /// kept in memory with it: a restore admits the command without one, and
    /// its reach then refuses an owner that needs a binding. A retry under the
    /// same identity and content is acknowledged again as
    /// [`CommandAcceptance::DuplicateReplay`] and never reduced twice.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Codec`] for a payload that is not a proposal,
    /// [`RuntimeError::RunTenantMismatch`] when the run belongs to another
    /// tenant, [`RuntimeError::ReadyWorkFull`] when `MAX_READY_WORK` commands
    /// are pending, [`RuntimeError::Command`] for a conflicting or foreign
    /// retry, the display check's refusal for a bound submission, and the
    /// journal's append and sync refusals. Nothing is written on any refusal
    /// but a sync refusal, whose entry stays on disk: no in-memory queue or
    /// question book holds it, and a restore is what admits it, once. After a
    /// sync refusal every later admit in this process, a retry included, is
    /// refused with the journal's typed error before the index moves (larry#209),
    /// so no path in this process admits the command. A new `Submit`, `Steer` or
    /// `Ask` past the journal's reserve is refused as
    /// [`RuntimeError::JournalFull`] or [`RuntimeError::JournalBytesFull`].
    pub(super) fn admit(
        &mut self,
        command: Command,
        display: Option<DisplayedEffect>,
        principal: Option<WorkerId>,
    ) -> Result<CommandAcceptance, RuntimeError> {
        let mut staged = self.staging();
        let acceptance = self.stage(&mut staged, command, display, principal)?;
        self.commit(staged)?;
        Ok(acceptance)
    }

    /// An empty batch of admissions over the pending set as it stands.
    pub(super) fn staging(&self) -> Staged {
        Staged {
            before: self.admitted.len(),
            questions: Vec::new(),
        }
    }

    /// Makes `staged` durable with one sync (larry#817). A refused sync takes
    /// every command the batch put in the pending set back out, so nothing in
    /// memory holds a command the caller is told failed; a question or an
    /// answer reaches the question book only once the sync returns.
    ///
    /// # Errors
    ///
    /// The journal's sync refusal, or the question book's refusal.
    pub(super) fn commit(&mut self, staged: Staged) -> Result<(), RuntimeError> {
        if let Err(refused) = self.journal.sync() {
            self.admitted.truncate(staged.before);
            return Err(refused);
        }
        for (question, answered_by) in staged.questions {
            self.questions.fold(&question, answered_by)?;
        }
        Ok(())
    }

    /// Checks `command` and puts it in the journal's index and in the pending
    /// set, unsynced: [`Runtime::commit`] makes the batch durable or takes it
    /// back. Every refusal writes nothing.
    pub(super) fn stage(
        &mut self,
        staged: &mut Staged,
        command: Command,
        display: Option<DisplayedEffect>,
        principal: Option<WorkerId>,
    ) -> Result<CommandAcceptance, RuntimeError> {
        // The ceiling is checked before the payload is decoded or journalled:
        // an oversized command costs one length read and leaves nothing held
        // (larry#212).
        let bytes = command.content().payload().len();
        let ceiling = self.settings.max_payload_bytes;
        if bytes > ceiling {
            return Err(RuntimeError::PayloadTooLarge { bytes, ceiling });
        }
        let run = target(&command)?;
        // A displayed submission is presented by the authenticated principal,
        // so another worker's display is refused below (larry#477).
        let display = display.map(|shown| shown.presented_by(principal));
        if display.is_some() && command.content().kind() != CommandKind::Submit {
            // A display is only ever made for a submission (E65).
            return Err(RuntimeError::UnsupportedCommand(command.content().kind()));
        }
        if self.journal.command(command.id()).is_none() {
            self.ensure_admitted_tenant(run, command.tenant())?;
            self.ensure_not_retired(run)?;
        }
        if self.needs_room(command.id())? {
            // The pending set is bounded twice: the whole set by
            // `MAX_READY_WORK`, and one tenant by its share of that bound, so a
            // tenant past its share is refused while another still admits
            // (larry#333).
            let share = self.settings.tenant_share(MAX_READY_WORK);
            let kind = command.content().kind();
            if self.pending_beside(kind, Some(command.tenant())) >= share {
                return Err(RuntimeError::ReadyWorkFull { capacity: share });
            }
            if self.pending_beside(kind, None) >= MAX_READY_WORK {
                return Err(RuntimeError::ReadyWorkFull {
                    capacity: MAX_READY_WORK,
                });
            }
            if kind == CommandKind::Submit {
                let proposal: WorkProposal =
                    lgwks_std::json::from_slice(command.content().payload())?;
                // Refused here, a scope-less submission leaves nothing written
                // (larry#476).
                proposal.ensure_scoped()?;
                let at = sample(&self.clock)?;
                self.validate_display(&command, &proposal, display.as_ref(), at)?;
            }
            if matches!(kind, CommandKind::Ask | CommandKind::Answer) {
                // A question or an answer counts as of its durable admission,
                // so it is judged against this instant before it is written.
                // An answer must come from the offer's authenticated principal
                // (E30, larry#331).
                let at = sample(&self.clock)?;
                self.check_question(&command, at, principal)?;
            }
            // New work stops at the journal's reserve, so what is admitted can
            // finish; a cancellation or an answer ends work and may use it
            // (larry#764).
            if matches!(
                kind,
                CommandKind::Submit | CommandKind::Steer | CommandKind::Ask
            ) {
                self.make_room(run, &command)?;
            }
        }
        let held = command.clone();
        // An answer is journaled with who the host authenticated for it, so a
        // restore judges it by that and not by the answer's own claim
        // (larry#486).
        let answered_by = principal.filter(|_| command.content().kind() == CommandKind::Answer);
        let acceptance = self.journal.accept_presented(command, answered_by)?;
        // A caller told its sync failed must not have the next tick execute the
        // command: `commit` takes the batch back out on a refused sync, the
        // entry stays on disk and a restore admits it exactly once (E28,
        // larry#182). The journal latches on that refusal (larry#209), so this
        // process's retry is refused and never reaches `DuplicateReplay`.
        if acceptance == CommandAcceptance::Initial {
            if matches!(
                held.content().kind(),
                CommandKind::Ask | CommandKind::Answer
            ) {
                staged.questions.push((held.clone(), answered_by));
            }
            self.admitted.push_back(Admitted {
                run,
                command: held,
                display,
                accepted: false,
            });
        }
        Ok(acceptance)
    }

    /// Refuses a run another tenant owns, by the run table or by a command
    /// already pending for it.
    fn ensure_admitted_tenant(&self, run: RunId, tenant: TenantId) -> Result<(), RuntimeError> {
        self.ensure_run_tenant(run, tenant)?;
        if let Some(owner) = self
            .admitted
            .iter()
            .find(|admitted| admitted.run == run && admitted.command.tenant() != tenant)
        {
            return Err(RuntimeError::RunTenantMismatch {
                run,
                expected: owner.command.tenant(),
                got: tenant,
            });
        }
        Ok(())
    }

    /// Whether `id` would take a place: neither the journal nor the rows of
    /// retired runs hold it. The journal answers a used identity itself, with
    /// the replay, the conflict or the retired run (larry#491).
    pub(super) fn needs_room(&self, id: CommandId) -> Result<bool, RuntimeError> {
        Ok(self.journal.command(id).is_none() && self.journal.retired().command(id)?.is_none())
    }

    /// Refuses a command for a run the journal retired (larry#489).
    fn ensure_not_retired(&self, run: RunId) -> Result<(), RuntimeError> {
        if self.journal.retired().owner(run)?.is_some() {
            return Err(RuntimeError::RunRetired { run });
        }
        Ok(())
    }

    /// The runs with a command admitted but not reduced.
    pub(super) fn pending_runs(&self) -> BTreeSet<RunId> {
        self.admitted.iter().map(|admitted| admitted.run).collect()
    }

    /// How many pending commands, `tenant`'s own when one is named, a new command of `kind`
    /// is bounded by. Until a restored host reaches its authority source its submissions wait
    /// and nothing drains them, so a cancel or an answer, which every tick takes, is bounded
    /// beside them: the stop control stays real, and the set stays under twice its bound
    /// (larry#1050).
    pub(super) fn pending_beside(&self, kind: CommandKind, tenant: Option<TenantId>) -> usize {
        let passes = matches!(kind, CommandKind::Cancel | CommandKind::Answer)
            && self.fence.awaiting_contact().is_some();
        self.admitted
            .iter()
            .filter(|admitted| tenant.is_none_or(|own| admitted.command.tenant() == own))
            .filter(|admitted| {
                !(passes && admitted.command.content().kind() == CommandKind::Submit)
            })
            .count()
    }

    /// Whether every effect of `run` has a definite disposition, so a
    /// correction may be promoted without contradicting one in flight. Such an
    /// effect has left the live table, so any entry of the run holds it back.
    fn settled(&self, run: RunId) -> bool {
        !self.live.values().any(|live| live.intent.run() == run)
    }

    /// Why `command` must wait, if it must: a correction its run is not
    /// settled for, or work whose question is pending.
    fn hold(&self, run: RunId, command: &Command, at: SystemTime) -> Option<Hold> {
        match command.content().kind() {
            CommandKind::Steer if !self.settled(run) => Some(Hold::Correction),
            CommandKind::Submit if self.awaits_answer(run, command, at) => Some(Hold::Answer),
            CommandKind::Submit
            | CommandKind::Steer
            | CommandKind::Cancel
            | CommandKind::Ask
            | CommandKind::Answer => None,
        }
    }

    /// Whether a cancellation of `run` is admitted and not yet reduced.
    pub(super) fn cancel_pending(&self, run: RunId) -> bool {
        self.admitted.iter().any(|admitted| {
            admitted.run == run && admitted.command.content().kind() == CommandKind::Cancel
        })
    }

    /// The bounded set of runs with a cancellation admitted but not reduced.
    pub(super) fn cancel_pending_runs(&self) -> BTreeSet<RunId> {
        self.admitted
            .iter()
            .filter(|admitted| admitted.command.content().kind() == CommandKind::Cancel)
            .map(|admitted| admitted.run)
            .collect()
    }

    /// Room in the journal for `command` as new work on `run`. A journal at its
    /// reserve retires its finished runs first, so a caller is refused only
    /// when open work holds the room (larry#764).
    fn make_room(&mut self, run: RunId, command: &Command) -> Result<(), RuntimeError> {
        let refused = match self.journal.admit_room(command) {
            Ok(()) => return Ok(()),
            Err(refused) => refused,
        };
        if !self.journal.take_unswept() {
            return Err(refused);
        }
        // A batch's staged records reach the file before a retirement rewrites
        // it; with nothing staged this touches no device (larry#817).
        self.journal.sync()?;
        self.retire_if_due()?;
        // The command's own run may have just left.
        self.ensure_not_retired(run)?;
        self.journal.admit_room(command)
    }

    /// Stage 2: reduces pending commands in journal order, at most
    /// `max_runs_per_tick` of them (E28).
    ///
    /// A correction its run is not settled for is held, and so is every later
    /// pending command of that run; other runs' commands pass it. One
    /// command's refusal is recorded in `report` and the stage goes on with
    /// the next command, unless it is the journal's own refusal (larry#329).
    pub(super) fn promote_admitted(
        &mut self,
        at: SystemTime,
        report: &mut TickReport,
    ) -> Result<(), RuntimeError> {
        let mut left = self.settings.max_runs_per_tick;
        let mut blocked: BTreeMap<RunId, Hold> = BTreeMap::new();
        let mut index = 0;
        while left > 0 {
            let Some(next) = self.admitted.get(index) else {
                break;
            };
            let run = next.run;
            let behind = match blocked.get(&run) {
                Some(&Hold::Answer) => !passes_answer_hold(next.command.content().kind()),
                Some(&Hold::Correction) => true,
                None => false,
            };
            if behind {
                index = index.saturating_add(1);
                continue;
            }
            if let Some(hold) = self.hold(run, &next.command, at) {
                blocked.entry(run).or_insert(hold);
                index = index.saturating_add(1);
                continue;
            }
            // The tenant is checked while the command still sits in the set,
            // so a refusal here leaves it pending rather than dropped.
            if let Err(error) = self.ensure_run_tenant(run, next.command.tenant()) {
                // The command stays pending; the report names the refusal and
                // every other run's command still passes (larry#329).
                self.refuse(report, TickItem::Command(next.command.id()), error)?;
                index = index.saturating_add(1);
                continue;
            }
            // Until a restored host reaches its authority source no reach is
            // made, and a reservation made now would never be sent: a fenced
            // effect reads as possibly sent and is only asked about. The
            // submission waits unreserved, with its run's later work, for the
            // first contact; a cancel still passes (larry#1050).
            if next.command.content().kind() == CommandKind::Submit
                && let Some(refusal) = self.fence.awaiting_contact()
            {
                let proposal: WorkProposal =
                    lgwks_std::json::from_slice(next.command.content().payload())?;
                report.fenced.push((proposal.operation(), refusal));
                blocked.entry(run).or_insert(Hold::Answer);
                index = index.saturating_add(1);
                continue;
            }
            // A run starts only while its facts have room. It waits, with its
            // run's later work, for the retirement that makes some; a cancel
            // still passes (larry#764).
            // A full journal is not held: its refused record ends the tick, as
            // the host must hear (larry#219).
            // A submission a restore found cut short has no acceptance left to
            // refuse, so it is refused here and stays pending: once its run has
            // moved, nothing would hold it (larry#1050).
            if next.accepted
                && self.journal.is_full()
                && let Err(error) = self.journal.start_room()
            {
                self.refuse(report, TickItem::Command(next.command.id()), error)?;
                blocked.entry(run).or_insert(Hold::Answer);
                index = index.saturating_add(1);
                continue;
            }
            if next.command.content().kind() == CommandKind::Submit
                && !self.journal.is_full()
                && let Err(error) = self.journal.start_room()
            {
                let item = TickItem::Command(next.command.id());
                report.refused.push((item, error));
                blocked.entry(run).or_insert(Hold::Answer);
                index = index.saturating_add(1);
                continue;
            }
            let Some(next) = self.admitted.remove(index) else {
                break;
            };
            left = left.saturating_sub(1);
            let id = next.command.id();
            if let Err(error) = self.reduce(next, index, at, report) {
                self.refuse(report, TickItem::Command(id), error)?;
                // A failed acceptance record puts the command back at this
                // index, so the loop steps past it: one failure costs one slot
                // of the tick's budget, never the whole tick. A refusal after
                // the acceptance is durable leaves the set, so the command now
                // at this index is the next one and is reduced (larry#371).
                let put_back = self
                    .admitted
                    .get(index)
                    .is_some_and(|admitted| admitted.command.id() == id);
                if put_back {
                    index = index.saturating_add(1);
                }
            }
        }
        Ok(())
    }

    /// Records `held`'s acceptance and folds it: work is gated and reserved, a
    /// cancellation requested, a question's run tracked for its tenant. A
    /// correction's or an answer's acceptance is the whole of its promotion:
    /// the journal is where its consumer reads it, and the answer was folded
    /// into the question book at admission (E30).
    ///
    /// The journal tells a reduced command from an unreduced one by its
    /// `CommandAccepted` fact, and a command journaled without that fact is
    /// pending (ADR 0025). When recording the acceptance fails, `held` goes
    /// back into the pending set at `place` before the error returns, so the
    /// next tick, or a restore, reduces it once; a retry of it is never a
    /// duplicate of a command nothing holds (larry#219, ADR 0041). The set
    /// keeps the slot the command left, so it stays within `MAX_READY_WORK`.
    /// A failure after the acceptance is recorded is the fold's own record:
    /// the command is reduced as far as the journal says.
    ///
    /// # Errors
    ///
    /// The acceptance record's refusal (a full journal, a latched one), or the
    /// fold's own refusal after it.
    fn reduce(
        &mut self,
        held: Admitted,
        place: usize,
        at: SystemTime,
        report: &mut TickReport,
    ) -> Result<(), RuntimeError> {
        let Admitted {
            run,
            command,
            display,
            accepted,
        } = held;
        let (id, tenant, kind) = (command.id(), command.tenant(), command.content().kind());
        // A command that would open a run takes its table and view room before
        // its acceptance is journalled: an accepted fact the table or the fold
        // cannot take leaves a journal no restore can reopen (larry#333).
        let room = if matches!(
            kind,
            CommandKind::Submit | CommandKind::Ask | CommandKind::Cancel
        ) {
            self.ensure_run_capacity(run, tenant)
        } else {
            Ok(())
        };
        // A submission a restore found cut short has its acceptance already
        // (larry#1050): one command has one.
        let recorded = room.and_then(|()| {
            if accepted {
                Ok(())
            } else {
                self.record_command_accepted(id, tenant, kind, run)
            }
        });
        if let Err(error) = recorded {
            let place = place.min(self.admitted.len());
            self.admitted.insert(
                place,
                Admitted {
                    run,
                    command,
                    display,
                    accepted,
                },
            );
            return Err(error);
        }
        // Only an accepted command is reported as admitted: one whose
        // acceptance record failed stays pending and is named as refused
        // (larry#371).
        report.admitted.push(id);
        match kind {
            CommandKind::Submit => {
                self.submit_work(&command, display.as_ref(), accepted, at, report)
            }
            CommandKind::Cancel => self.request_cancellation(tenant, run),
            CommandKind::Ask => self.track_run(run, tenant),
            CommandKind::Steer | CommandKind::Answer => Ok(()),
        }
    }

    /// Tracks `run` for `tenant` and walks it to the state its effect is gated
    /// in, skipping what a `resumed` submission's run already recorded.
    fn open(&mut self, run: RunId, tenant: TenantId, resumed: bool) -> Result<(), RuntimeError> {
        // Admissibility is decided from the runtime's own run table, never
        // inferred from the projection alone: recording the command already
        // created a run view, so a projection-based check would read `Draft`
        // and skip the admission step. A tracked run still in `Draft` was
        // tracked by a question asked before its work (E30) and was never
        // admitted.
        let is_new = !self.runs.contains_key(&run)
            || matches!(self.projection.run_state(run), None | Some(RunState::Draft));
        self.track_run(run, tenant)?;

        if is_new {
            self.advance(run, TransitionEvent::Admit)?;
        }
        let reached = self.projection.run_state(run);
        let started = matches!(reached, Some(RunState::Running | RunState::Reconciling));
        if !(resumed && started) {
            self.advance(run, TransitionEvent::Start)?;
        }
        if !(resumed && reached == Some(RunState::Reconciling)) {
            self.advance(run, TransitionEvent::EnterReconciling)?;
        }
        Ok(())
    }

    /// Gates and durably reserves a proposal before reaching its owner. A
    /// `resumed` one was cut short by a crash, and takes only the steps its
    /// run has not recorded (larry#1050).
    pub(super) fn admit_work(
        &mut self,
        command: &Command,
        proposal: &WorkProposal,
        display: Option<&DisplayedEffect>,
        resumed: bool,
        at: SystemTime,
        report: &mut TickReport,
    ) -> Result<(), RuntimeError> {
        let (tenant, command_id) = (command.tenant(), command.id());
        let run = proposal.run();
        let dedup_scope = super::retry::dedup_scope(tenant)?;
        // A display approved at an earlier epoch is not a standing entitlement.
        // The command may have waited in the pending set since it was shown,
        // and a revocation since then withdraws the generation it approved
        // (larry#332). A ready command is checked at admission already; this
        // re-check is what covers the held one when its reduce finally comes.
        if let Some(shown) = display
            && shown.epoch != self.fence.epoch()?
        {
            // The command's acceptance is already durable, so the refusal is
            // recorded beside it: the report dies with the process, and a
            // restart must still say why the command never ran (larry#371).
            self.record_command_refused(
                command_id,
                tenant,
                run,
                CommandRefusal::StaleDisplayEpoch,
            )?;
            return Err(BindingError::Changed {
                field: BindingField::SecurityEpoch,
            }
            .into());
        }
        // One operation id names one effect of one tenant: the live table, the
        // journal fold and the fence's revocation by name all key by it. A reuse
        // is refused before its run moves, so no transition is journaled for an
        // effect that never exists, and the refusal is recorded beside the
        // durable acceptance so a restart reads it (larry#198, larry#371). The
        // fold answers, as a closed effect holds no live entry (larry#809), and
        // the retired rows answer for runs that left the fold (larry#786).
        if self.projection.effect_run(proposal.operation()).is_some()
            || self.journal.retired().reserved(proposal.operation())?
        {
            self.record_command_refused(
                command_id,
                tenant,
                run,
                CommandRefusal::DuplicateOperation,
            )?;
            return Err(RuntimeError::DuplicateOperation {
                operation: proposal.operation(),
            });
        }
        // A command a restore holds pending can reach here naming no scope.
        // It is refused before its run moves, and the refusal is recorded for
        // a restart to read (larry#476).
        if let Err(error) = proposal.ensure_scoped() {
            self.record_command_refused(command_id, tenant, run, CommandRefusal::NoScope)?;
            return Err(error.into());
        }
        // The per-run ceiling is checked before the run advances and before its
        // last transition is journalled, so effect N+1 on a run already at the
        // ceiling is refused `EffectLimitReached` with nothing written (larry#863).
        if self.projection.effect_count(run) >= MAX_EFFECTS_PER_RUN {
            return Err(RuntimeError::EffectLimitReached {
                run,
                capacity: MAX_EFFECTS_PER_RUN,
            });
        }
        self.open(run, tenant, resumed)?;
        // A question bound to this effect is the only way past it: an
        // approval covering its exact content and scopes, never a timeout
        // (D25, E30).
        if let Err(reason) = self.approved(tenant, proposal, command.content(), at) {
            report.denied.push((proposal.operation(), reason));
            self.advance(run, TransitionEvent::Fail)?;
            return Ok(());
        }

        // The admission epoch comes from the fence and the tenant from the run
        // table, never from the proposal: a command cannot declare the security
        // generation it is admitted under or the tenant it is admitted for, so
        // a hostile generator cannot name a generation that outlives a
        // revocation, or record an effect — or re-attribute a run after a
        // restart — to a tenant it does not own (D42, E63). The pinned budget
        // snapshot is that tenant's own remainder, so the decision bounds one
        // tenant's spend and never another's (larry#208).
        let tenant = self.tenant_of(run)?;
        let mut pinned = self.pinned_inputs(tenant, proposal, at)?;
        if let Some(shown) = display {
            shown.constrain(&mut pinned);
        }
        let admitted_at = pinned.request.observed_at();
        let valid_until = pinned.validity.valid_until;
        let authorization = match crate::runtime::gate::authorize(&pinned) {
            Ok(record) => record,
            Err(RuntimeError::Denied { operation, reason }) => {
                report.denied.push((operation, reason));
                self.advance(run, TransitionEvent::Fail)?;
                return Ok(());
            }
            Err(other) => return Err(other),
        };

        // Reservation: the intent is durable *before* the effect can leave,
        // and the budget is deducted against the same pinned snapshot that was
        // just recorded, so replay re-derives the identical decision.
        let intent = proposal.intent(tenant, self.fence.epoch()?);
        let intent = match display {
            Some(shown) => intent.with_binding(*shown.binding()),
            None => intent,
        };
        let proof = crate::runtime::gate::Proof::issue(&pinned, &self.clock);
        let boundary = display.map(|shown| shown.boundary(pinned.request.clone()));
        self.record_intent(run, intent, authorization, boundary.as_ref())?;
        // One budget per tenant (larry#208): the cost comes out of this run's
        // own tenant's counter, never a pool the other tenants share. The
        // counter is seeded from the remainder a tenant with no counter left,
        // so a returning tenant starts where its retired runs ended instead of
        // reading a fresh budget (larry#864, larry#489).
        let remaining = self.remaining_budget(tenant);
        self.budgets
            .insert(tenant, remaining.saturating_sub(proposal.cost()));
        report.authorized.push(intent.operation());
        self.live.insert(
            intent.operation(),
            LiveEffect {
                intent,
                dedup_scope,
                proof,
                boundary,
                // Nothing has reached the owner yet: the reservation is
                // durable, and the reach that follows is what sets this.
                sent: false,
                dispatched: None,
                dispatches: 0,
                reconciliations: 0,
                dispatched_at_tick: self.tick_count,
                admitted_at,
                valid_until,
            },
        );

        self.dispatch(run, intent, at, report)
    }
}
