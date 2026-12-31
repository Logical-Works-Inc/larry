//! E28 (larry#100, specification R44, D25): one accepted identity across a
//! crash after durable admission, a conflicting retry refused, and a
//! correction promoted only at a safe boundary.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use crate::contracts::authority::SecurityEpoch;
use crate::contracts::authority::{BudgetUnit, Scope};
use crate::contracts::command::{Command, CommandAcceptance, CommandContent, CommandKind};
use crate::contracts::effect::{EffectOutcome, ReconciliationStrategy};
use crate::contracts::event::EventKind;
use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId};
use crate::contracts::replay::{CapabilitySnapshot, PolicySnapshot, ValiditySnapshot};
use crate::contracts::state::RunState;
use lgwks_runtime::kernel::clock::Clock;
use lgwks_runtime::kernel::journal::JournalError;

use crate::admitted::admitted;
use crate::runtime::MAX_READY_WORK;
use crate::runtime::error::RuntimeError;
use crate::runtime::journal::{Journal, JournalEntry, JournalKey};
use crate::runtime::owner::fixture::ScriptedOwner;
use crate::runtime::payload::{CommandAcceptedPayload, WorkProposal};
use crate::runtime::projection::{FoldProjection, ProjectionBackend};
use crate::runtime::protocol::{
    MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, ProtocolCapability, ProtocolOffer,
    ProtocolVersionRange,
};
use crate::runtime::restore;
use crate::runtime::{Runtime, RuntimeSettings};

mod sim_batch;
mod sim_bounds;
mod sim_contact;
mod sim_reduce;

// The shared temp guard of the repository's tests (larry#311), included as source so this crate
// loads it once as a module (the journal's tests) and once as an include.
include!("../../../tests/support/temp_dir.rs");

type Outcome = Result<(), Box<dyn std::error::Error>>;
type Rt = Runtime<FoldProjection, ScriptedOwner>;

/// The instant every runtime here starts at.
const START_SECS: u64 = 1_700_000_000;

/// The key every durable journal here is tagged under.
const JOURNAL_KEY: JournalKey = JournalKey::new([3; 32]);

fn ids(byte: u8, seed: u64) -> [u8; 16] {
    let mut bytes = [byte; 16];
    for (slot, mix) in bytes.iter_mut().skip(8).zip(seed.to_be_bytes()) {
        *slot ^= mix;
    }
    bytes
}

fn settings() -> Result<RuntimeSettings, Box<dyn std::error::Error>> {
    let until = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(START_SECS + 3_600))
        .ok_or("fixture time overflow")?;
    Ok(RuntimeSettings::with_defaults(
        PolicySnapshot::new(1, [Scope::FileRead].into_iter().collect()),
        CapabilitySnapshot::new([Scope::FileRead].into_iter().collect()),
        ValiditySnapshot::new(until),
        BudgetUnit::Requests,
        100,
    ))
}

fn clock() -> Clock {
    Clock::virtual_at(Duration::from_secs(START_SECS))
}

fn memory(owner: ScriptedOwner) -> Result<Rt, Box<dyn std::error::Error>> {
    Ok(Runtime::new(settings()?, owner, clock())?)
}

fn durable(owner: ScriptedOwner, path: &Path) -> Result<Rt, Box<dyn std::error::Error>> {
    let settings = settings()?;
    let journal = Journal::open(path, settings.journal_capacity, &JOURNAL_KEY)?;
    Ok(restore(settings, owner, clock(), journal)?)
}

fn journal_file(name: &str, seed: u64) -> Result<(TempDir, PathBuf), std::io::Error> {
    let guard = TempDir::new()?;
    let path = guard
        .path()
        .join(format!("larry-e28-{name}-{seed}.journal"));
    Ok((guard, path))
}

/// A unit of work: one `FileRead` effect costing one request.
fn work_body(run: RunId, tenant: TenantId, operation: OperationId) -> WorkProposal {
    WorkProposal::new(
        run,
        tenant,
        operation,
        [Scope::FileRead].into_iter().collect(),
        1,
        BudgetUnit::Requests,
        ReconciliationStrategy::Queryable,
    )
}

/// The body of a correction or a cancellation: no scope, no cost.
fn idle_body(run: RunId, tenant: TenantId, operation: OperationId) -> WorkProposal {
    WorkProposal::new(
        run,
        tenant,
        operation,
        BTreeSet::new(),
        0,
        BudgetUnit::Requests,
        ReconciliationStrategy::Queryable,
    )
}

fn command(
    id: CommandId,
    kind: CommandKind,
    body: &WorkProposal,
) -> Result<Command, Box<dyn std::error::Error>> {
    let payload = lgwks_std::json::to_vec(body)?.into_boxed_slice();
    Ok(Command::new(
        id,
        body.tenant(),
        Vec::new(),
        CommandContent::new(kind, payload),
    )?)
}

/// The commands the journal records an acceptance for, in order.
fn accepted(journal: &Journal) -> Result<Vec<CommandId>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    for entry in journal.entries() {
        if let JournalEntry::Event(ref event) = *entry
            && event.kind() == EventKind::CommandAccepted
        {
            let payload: CommandAcceptedPayload = lgwks_std::json::from_slice(event.payload())?;
            out.push(payload.command);
        }
    }
    Ok(out)
}

/// Admission without a display, the form every case but the display one uses.
trait Ack {
    fn ack(&mut self, command: Command) -> Result<CommandAcceptance, RuntimeError>;
}

impl Ack for Rt {
    fn ack(&mut self, command: Command) -> Result<CommandAcceptance, RuntimeError> {
        self.admit(command, None, None)
    }
}

fn pending(runtime: &Rt) -> Vec<CommandId> {
    runtime
        .admitted
        .iter()
        .map(|admitted| admitted.command.id())
        .collect()
}

/// A seeded submit: the guard holding its journal directory, the journal file, the `Submit`
/// command's identity, and the command itself, so the seeded admission cases share one fixture.
fn seeded_submit(
    seed: u64,
    name: &str,
) -> Result<(TempDir, PathBuf, CommandId, Command), Box<dyn std::error::Error>> {
    let (guard, path) = journal_file(name, seed)?;
    let (run, tenant) = (
        admitted(RunId::from_bytes, ids(1, seed)),
        admitted(TenantId::from_bytes, ids(2, seed)),
    );
    let body = work_body(run, tenant, admitted(OperationId::from_bytes, ids(3, seed)));
    let id = admitted(CommandId::from_bytes, ids(4, seed));
    let command = command(id, CommandKind::Submit, &body)?;
    Ok((guard, path, id, command))
}

/// R44/E28: for every seed, an acknowledged admission survives the runtime's
/// death before any tick, is reduced exactly once after restore, a retry is a
/// duplicate, and a conflicting retry is refused with nothing written.
#[test]
fn sim_an_acknowledged_admission_survives_a_crash_and_is_reduced_once() -> Outcome {
    for seed in 0..32_u64 {
        let (_guard, path, id, first) = seeded_submit(seed, "ack")?;
        let body = work_body(
            admitted(RunId::from_bytes, ids(1, seed)),
            admitted(TenantId::from_bytes, ids(2, seed)),
            admitted(OperationId::from_bytes, ids(3, seed)),
        );
        let mut runtime = durable(ScriptedOwner::new(), &path)?;
        assert_eq!(runtime.ack(first.clone())?, CommandAcceptance::Initial);
        let len = runtime.journal().len();
        drop(runtime);

        let mut restored = durable(ScriptedOwner::new(), &path)?;
        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        assert_eq!(
            restored.journal().len(),
            len,
            "seed {seed}: the ack is on disk"
        );
        assert_eq!(
            pending(&restored),
            [id],
            "seed {seed}: pending again after restore"
        );
        assert_eq!(restored.ack(first)?, CommandAcceptance::DuplicateReplay);
        assert_eq!(
            restored.tick()?.admitted(),
            &[id],
            "seed {seed}: reduced once"
        );
        assert!(pending(&restored).is_empty());

        let mut changed = body;
        changed.cost = 2;
        let before = restored.journal().len();
        let conflict = restored.ack(command(id, CommandKind::Submit, &changed)?);
        assert!(
            matches!(conflict, Err(RuntimeError::Command(_))),
            "seed {seed}: a conflicting retry is refused: {conflict:?}"
        );
        assert_eq!(
            restored.journal().len(),
            before,
            "seed {seed}: nothing written"
        );
        assert!(
            restored.tick()?.admitted().is_empty(),
            "seed {seed}: no second run"
        );
        assert_eq!(accepted(restored.journal())?, [id]);
        drop(restored);
        let reopened = durable(ScriptedOwner::new(), &path)?;
        assert!(
            pending(&reopened).is_empty(),
            "seed {seed}: the reduction is on disk"
        );
        drop(reopened);
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

/// E28: a correction submitted while its run's effect is unresolved stays
/// pending through reconciliation, a later command of that run waits behind it,
/// another run passes it, and it is promoted on the next boundary.
#[test]
fn a_correction_waits_for_its_runs_effect_to_settle() -> Outcome {
    let (run, other, tenant) = (
        admitted(RunId::from_bytes, [1; 16]),
        admitted(RunId::from_bytes, [2; 16]),
        admitted(TenantId::from_bytes, [3; 16]),
    );
    let work = admitted(OperationId::from_bytes, [4; 16]);
    let owner = ScriptedOwner::scripted([
        EffectOutcome::Unknown { operation: work },
        EffectOutcome::Succeeded { operation: work },
    ]);
    let mut runtime = memory(owner)?;
    let submit = admitted(CommandId::from_bytes, [5; 16]);
    runtime.ack(command(
        submit,
        CommandKind::Submit,
        &work_body(run, tenant, work),
    )?)?;
    assert_eq!(runtime.tick()?.admitted(), &[submit]);

    let steer = admitted(CommandId::from_bytes, [6; 16]);
    let cancel = admitted(CommandId::from_bytes, [7; 16]);
    let elsewhere = admitted(CommandId::from_bytes, [8; 16]);
    let idle = admitted(OperationId::from_bytes, [9; 16]);
    runtime.ack(command(
        steer,
        CommandKind::Steer,
        &idle_body(run, tenant, idle),
    )?)?;
    runtime.ack(command(
        cancel,
        CommandKind::Cancel,
        &idle_body(run, tenant, idle),
    )?)?;
    runtime.ack(command(
        elsewhere,
        CommandKind::Steer,
        &idle_body(other, tenant, idle),
    )?)?;

    let held = runtime.tick()?;
    assert_eq!(
        held.admitted(),
        &[elsewhere],
        "another run passes the held correction"
    );
    assert_eq!(
        held.reconciled(),
        &[work],
        "the effect settles in this tick's stage 3"
    );
    assert_eq!(
        pending(&runtime),
        [steer, cancel],
        "the correction held, the cancel behind it"
    );

    let promoted = runtime.tick()?;
    assert_eq!(
        promoted.admitted(),
        &[steer, cancel],
        "promoted at the next boundary, in order"
    );
    assert_eq!(
        accepted(runtime.journal())?,
        [submit, elsewhere, steer, cancel]
    );
    assert_eq!(
        runtime.projection().run_state(run),
        Some(RunState::Completed)
    );
    Ok(())
}

/// E28: a permanently unknown effect is not a definite disposition, so the
/// correction stays pending however many ticks pass.
#[test]
fn a_permanent_unknown_keeps_a_correction_pending() -> Outcome {
    let (run, tenant) = (
        admitted(RunId::from_bytes, [1; 16]),
        admitted(TenantId::from_bytes, [2; 16]),
    );
    let work = admitted(OperationId::from_bytes, [3; 16]);
    let owner = ScriptedOwner::scripted([EffectOutcome::Unknown { operation: work }]);
    let mut runtime = memory(owner)?;
    let mut body = work_body(run, tenant, work);
    body.strategy = ReconciliationStrategy::RequiresHuman;
    runtime.ack(command(
        admitted(CommandId::from_bytes, [4; 16]),
        CommandKind::Submit,
        &body,
    )?)?;
    runtime.tick()?;
    let steer = admitted(CommandId::from_bytes, [5; 16]);
    let idle = admitted(OperationId::from_bytes, [6; 16]);
    runtime.ack(command(
        steer,
        CommandKind::Steer,
        &idle_body(run, tenant, idle),
    )?)?;
    for _ in 0..4 {
        assert!(
            runtime.tick()?.admitted().is_empty(),
            "the correction is never promoted"
        );
    }
    assert_eq!(pending(&runtime), [steer]);
    assert_eq!(
        runtime.projection().run_state(run),
        Some(RunState::OutcomeUnknown)
    );
    Ok(())
}

/// D42/E28: a second tenant cannot admit onto a run whose first command is
/// still pending, and its refusal writes nothing.
#[test]
fn a_foreign_tenant_cannot_admit_onto_a_pending_run() -> Outcome {
    let run = admitted(RunId::from_bytes, [1; 16]);
    let (owner_tenant, foreign) = (
        admitted(TenantId::from_bytes, [2; 16]),
        admitted(TenantId::from_bytes, [3; 16]),
    );
    let work = admitted(OperationId::from_bytes, [4; 16]);
    let mut runtime = memory(ScriptedOwner::new())?;
    let first = work_body(run, owner_tenant, work);
    runtime.ack(command(
        admitted(CommandId::from_bytes, [5; 16]),
        CommandKind::Submit,
        &first,
    )?)?;
    let before = runtime.journal().len();
    let steer = idle_body(run, foreign, admitted(OperationId::from_bytes, [6; 16]));
    let refused = runtime.ack(command(
        admitted(CommandId::from_bytes, [7; 16]),
        CommandKind::Steer,
        &steer,
    )?);
    assert!(
        matches!(refused, Err(RuntimeError::RunTenantMismatch { got, .. }) if got == foreign),
        "the foreign tenant is refused: {refused:?}"
    );
    assert_eq!(runtime.journal().len(), before, "the refusal wrote nothing");
    assert_eq!(pending(&runtime).len(), 1);
    Ok(())
}

/// The payload ceiling is exact (larry#212, CWE-770): a command whose payload is exactly
/// `max_payload_bytes` is admitted, and under a ceiling one byte lower it is refused with
/// nothing journalled.
#[test]
fn a_payload_at_the_ceiling_is_admitted_and_one_byte_past_it_is_refused() -> Outcome {
    let run = admitted(RunId::from_bytes, [1; 16]);
    let tenant = admitted(TenantId::from_bytes, [2; 16]);
    let body = work_body(run, tenant, admitted(OperationId::from_bytes, [3; 16]));
    let submit = command(
        admitted(CommandId::from_bytes, [4; 16]),
        CommandKind::Submit,
        &body,
    )?;
    let bytes = submit.content().payload().len();
    let mut ceiling_at = settings()?;
    ceiling_at.max_payload_bytes = bytes;
    let mut at: Rt = Runtime::new(ceiling_at, ScriptedOwner::new(), clock())?;
    assert_eq!(at.ack(submit.clone())?, CommandAcceptance::Initial);
    let mut ceiling_under = settings()?;
    ceiling_under.max_payload_bytes = bytes.saturating_sub(1);
    let mut under: Rt = Runtime::new(ceiling_under, ScriptedOwner::new(), clock())?;
    let refused = under.ack(submit);
    assert!(
        matches!(refused, Err(RuntimeError::PayloadTooLarge { bytes: got, ceiling })
            if got == bytes && ceiling == bytes.saturating_sub(1)),
        "one byte past the ceiling is refused: {refused:?}"
    );
    assert_eq!(under.journal().len(), 0, "the refusal wrote nothing");
    Ok(())
}

/// E28/E47: a retry of a reduced command is answered as a duplicate and takes
/// no pending slot, and the command admitted after it is reduced by the next
/// tick.
#[test]
fn a_duplicate_retry_does_not_stop_the_next_command() -> Outcome {
    let tenant = admitted(TenantId::from_bytes, [1; 16]);
    let mut runtime = memory(ScriptedOwner::new())?;
    let first = command(
        admitted(CommandId::from_bytes, [2; 16]),
        CommandKind::Steer,
        &idle_body(
            admitted(RunId::from_bytes, [3; 16]),
            tenant,
            admitted(OperationId::from_bytes, [4; 16]),
        ),
    )?;
    runtime.ack(first.clone())?;
    assert_eq!(runtime.tick()?.admitted(), &[first.id()]);
    let next = command(
        admitted(CommandId::from_bytes, [5; 16]),
        CommandKind::Steer,
        &idle_body(
            admitted(RunId::from_bytes, [6; 16]),
            tenant,
            admitted(OperationId::from_bytes, [7; 16]),
        ),
    )?;
    assert_eq!(
        runtime.ack(first)?,
        CommandAcceptance::DuplicateReplay,
        "the retry is a duplicate"
    );
    assert!(pending(&runtime).is_empty(), "a duplicate takes no slot");
    runtime.ack(next.clone())?;
    assert_eq!(
        runtime.tick()?.admitted(),
        &[next.id()],
        "the command behind it is reduced"
    );
    Ok(())
}

/// E28: a correction is held while its run's effect is open, stays pending,
/// and the next run's command passes it in the same tick.
#[test]
fn a_held_correction_lets_the_next_run_pass() -> Outcome {
    let (run, other, tenant) = (
        admitted(RunId::from_bytes, [1; 16]),
        admitted(RunId::from_bytes, [2; 16]),
        admitted(TenantId::from_bytes, [3; 16]),
    );
    let work = admitted(OperationId::from_bytes, [4; 16]);
    let mut runtime = memory(ScriptedOwner::new())?;
    runtime.ack(command(
        admitted(CommandId::from_bytes, [5; 16]),
        CommandKind::Submit,
        &work_body(run, tenant, work),
    )?)?;
    runtime.tick()?;
    let idle = admitted(OperationId::from_bytes, [6; 16]);
    let held = command(
        admitted(CommandId::from_bytes, [7; 16]),
        CommandKind::Steer,
        &idle_body(run, tenant, idle),
    )?;
    let passing = command(
        admitted(CommandId::from_bytes, [8; 16]),
        CommandKind::Steer,
        &idle_body(other, tenant, idle),
    )?;
    runtime.ack(held.clone())?;
    runtime.ack(passing.clone())?;
    assert_eq!(
        runtime.tick()?.admitted(),
        &[passing.id()],
        "the next run passes"
    );
    assert_eq!(pending(&runtime), [held.id()], "the correction is pending");
    Ok(())
}

/// The pending set holds nothing until the journal's sync returns: an admission
/// whose sync refuses writes its entry but leaves the queue and the question
/// book untouched, so the following tick runs nothing and the owner is never
/// reached, and a restore over the same file admits the command once (larry#182
/// defect 7, ADR 0036).
#[test]
fn sim_a_sync_refusal_admits_nothing_and_a_restore_admits_once() -> Outcome {
    for seed in 0..8_u64 {
        let (_guard, path, id, command) = seeded_submit(seed, "admitsync")?;
        // The journal refuses the acknowledgment of its own append, as a store
        // whose confirmation was lost does: the bytes landed, the caller was
        // told nothing was durable.
        let settings = settings()?;
        let journal =
            Journal::open(&path, settings.journal_capacity, &JOURNAL_KEY)?.lost_acknowledgement();
        let mut runtime: Rt = restore(settings, ScriptedOwner::new(), clock(), journal)?;
        let refused = runtime.ack(command);
        assert!(
            matches!(refused, Err(RuntimeError::Durable(_))),
            "seed {seed}: the admission returns the sync refusal: {refused:?}"
        );
        // Nothing in memory moved: the following tick runs nothing and the owner
        // is never reached.
        let after = runtime.tick()?;
        assert!(
            after.admitted().is_empty(),
            "seed {seed}: the refused admission executes nothing"
        );
        assert!(
            runtime.owner().dispatched().is_empty(),
            "seed {seed}: the owner is never reached by the refused admission"
        );
        drop(runtime);

        // The entry the refused sync left on disk is admitted by a restore, in
        // journal order, and reduced exactly once.
        let mut restored = durable(ScriptedOwner::new(), &path)?;
        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        assert_eq!(
            restored.tick()?.admitted(),
            &[id],
            "seed {seed}: the restore admits the journaled command exactly once"
        );
        assert!(
            restored.tick()?.admitted().is_empty(),
            "seed {seed}: the command is never admitted twice"
        );
        drop(restored);
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

/// The offer a headless submitter presents, the shape the executor's gate offers.
fn offer(tenant: TenantId) -> ProtocolOffer {
    ProtocolOffer::new(
        tenant,
        ProtocolVersionRange::new(MIN_PROTOCOL_VERSION, MAX_PROTOCOL_VERSION),
        BTreeSet::from([ProtocolCapability::SubmitCommand]),
        true,
        false,
    )
}

/// Whether `result` is the typed refusal a journal whose sync was refused gives
/// every later write: the outcome of that sync is unknown.
fn sync_refused<T>(result: &Result<T, RuntimeError>) -> bool {
    matches!(
        result,
        Err(RuntimeError::Durable(JournalError::OutcomeUnknown { .. }))
    )
}

/// larry#182 defect 7 under a retry, through the executor's ingress: a sync
/// refusal leaves the entry on the file, the process refuses every later write
/// of that journal with the typed error, so the retry runs nothing; another
/// tenant's journal in the same process is unaffected; a restore over the same
/// file admits the command exactly once, and a second retry admits nothing.
#[test]
fn sim_a_retry_after_a_sync_refusal_is_refused_and_a_restore_admits_once() -> Outcome {
    for seed in 0..64_u64 {
        let (_guard, path, id, first) = seeded_submit(seed, "retrysync")?;
        let tenant = first.tenant();
        assert!(
            offer(tenant).serves_questions().is_err(),
            "seed {seed}: the executor's offer is headless, so it serves no question"
        );
        let settings = settings()?;
        let journal =
            Journal::open(&path, settings.journal_capacity, &JOURNAL_KEY)?.lost_acknowledgement();
        let mut runtime: Rt = restore(settings, ScriptedOwner::new(), clock(), journal)?;
        let refused = runtime.submit_protocol(&offer(tenant), first.clone(), None);
        assert!(
            matches!(refused, Err(RuntimeError::Durable(_))),
            "seed {seed}: the admission returns the sync refusal: {refused:?}"
        );
        let retry = runtime.submit_protocol(&offer(tenant), first.clone(), None);
        assert!(
            sync_refused(&retry),
            "seed {seed}: the retry is refused with the typed error: {retry:?}"
        );
        assert!(pending(&runtime).is_empty(), "seed {seed}: nothing pending");
        assert!(
            runtime.tick()?.admitted().is_empty(),
            "seed {seed}: the retry executes nothing"
        );
        assert!(
            runtime.owner().dispatched().is_empty(),
            "seed {seed}: the owner is never reached"
        );

        // Another tenant's journal, opened while this one is refused, admits.
        let (_guard, other_path, _, other) = seeded_submit(seed + 1_000, "retryother")?;
        let mut elsewhere = durable(ScriptedOwner::new(), &other_path)?;
        assert_eq!(
            elsewhere.ack(other)?,
            CommandAcceptance::Initial,
            "seed {seed}: another tenant is unaffected"
        );
        drop(elsewhere);
        std::fs::remove_file(&other_path)?;
        drop(runtime);

        // A restore over the same file admits the command once.
        let mut restored = durable(ScriptedOwner::new(), &path)?;
        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        assert_eq!(
            restored.tick()?.admitted(),
            &[id],
            "seed {seed}: the restore admits the journaled command once"
        );
        assert!(
            restored.tick()?.admitted().is_empty(),
            "seed {seed}: never admitted twice"
        );
        assert_eq!(
            accepted(restored.journal())?,
            [id],
            "seed {seed}: reduced once"
        );

        // A second retry after the successful one admits nothing.
        assert_eq!(
            restored.ack(first)?,
            CommandAcceptance::DuplicateReplay,
            "seed {seed}: a later retry is a duplicate"
        );
        assert!(
            pending(&restored).is_empty(),
            "seed {seed}: nothing pending"
        );
        assert!(
            restored.tick()?.admitted().is_empty(),
            "seed {seed}: the second retry executes nothing"
        );
        drop(restored);
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

#[test]
fn restore_refuses_an_accepted_command_with_an_undecodable_payload() -> Result<(), RuntimeError> {
    let mut journal = Journal::new(4)?;
    let command = Command::new(
        admitted(CommandId::from_bytes, [1; 16]),
        admitted(TenantId::from_bytes, [2; 16]),
        Vec::new(),
        CommandContent::new(CommandKind::Submit, Box::from(&b"not json"[..])),
    )?;
    journal.accept_command(command)?;
    assert!(matches!(
        super::recover(&journal, &FoldProjection::default()),
        Err(RuntimeError::Codec(_))
    ));
    Ok(())
}

/// Cell 05: the pending set holds at most `MAX_READY_WORK` commands; the next
/// is refused with nothing written, and a tick drains room for it.
#[test]
fn the_pending_set_refuses_past_its_bound_and_recovers() -> Outcome {
    let tenant = admitted(TenantId::from_bytes, [1; 16]);
    let mut runtime = memory(ScriptedOwner::new())?;
    let steer = |index: u32| -> Result<Command, Box<dyn std::error::Error>> {
        let mut bytes = [9_u8; 16];
        bytes[..4].copy_from_slice(&index.to_be_bytes());
        let body = idle_body(
            admitted(RunId::from_bytes, bytes),
            tenant,
            admitted(OperationId::from_bytes, bytes),
        );
        command(
            admitted(CommandId::from_bytes, bytes),
            CommandKind::Steer,
            &body,
        )
    };
    let bound = u32::try_from(MAX_READY_WORK)?;
    for index in 0..bound {
        runtime.ack(steer(index)?)?;
    }
    let before = runtime.journal().len();
    let refused = runtime.ack(steer(bound)?);
    assert!(
        matches!(refused, Err(RuntimeError::ReadyWorkFull { capacity }) if capacity == MAX_READY_WORK),
        "past the bound is refused: {refused:?}"
    );
    assert_eq!(runtime.journal().len(), before, "the refusal wrote nothing");
    assert!(
        !runtime.tick()?.admitted().is_empty(),
        "a tick drains the set"
    );
    assert_eq!(runtime.ack(steer(bound)?)?, CommandAcceptance::Initial);
    Ok(())
}
