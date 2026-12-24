//! Issue #216 benchmark: the three hot paths must scale with open work, not history.
//!
//! The benchmark drives the public runtime ingress and tick. It builds recorded
//! runs, settled questions, or terminal receipts at each requested size, then
//! samples the named operation 64 times. Peak RSS is read by `support/rss.rs` outside
//! the timed operation.

use crate::support;

use std::collections::BTreeSet;
use std::io::Write;
use std::time::{Duration, Instant};

use lgwks_larry::contracts::authority::{BudgetUnit, Scope, SecurityEpoch};
use lgwks_larry::contracts::binding::PayloadHasher;
use lgwks_larry::contracts::command::{Command, CommandContent, CommandKind};
use lgwks_larry::contracts::effect::{
    EffectIntent, EffectOutcome, ReconciliationStrategy, TerminalDisposition, TerminalReceipt,
};
use lgwks_larry::contracts::event::{Event, EventKind, EventSequence};
use lgwks_larry::contracts::ids::{
    CommandId, ContentDigest, EffectId, OperationId, RunId, TenantId, WorkerId,
};
use lgwks_larry::contracts::replay::{
    self, BudgetSnapshot, CapabilitySnapshot, EffectRequest, PinnedInputs, PolicySnapshot,
    ReplayRecord, ValiditySnapshot,
};
use lgwks_larry::runtime::journal::Journal;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::payload::{IntentPayload, OutcomePayload, ReceiptPayload};
use lgwks_larry::runtime::projection::ProjectionBackend;
use lgwks_larry::runtime::{Answer, Decision, Question, RuntimeSettings, Subject, restore};

use crate::rss;

use rss::rss_kib;
use support::admitted::admitted;
use support::{Client, TestRuntime, clock, proposal, settings, submit, tenant};

const SAMPLES: usize = 64;
const BATCH: usize = 128;
const MAX_BENCH_RUNS: usize = 60_000;

fn wide(index: usize, lead: u8) -> [u8; 16] {
    let mut bytes = [lead; 16];
    for (slot, byte) in bytes.iter_mut().skip(8).zip(index.to_be_bytes()) {
        *slot = byte;
    }
    bytes
}

fn bench_settings() -> Result<RuntimeSettings, Box<dyn std::error::Error>> {
    let mut configured = settings(&[Scope::FileRead], &[Scope::FileRead], 1_000_000)?;
    configured.journal_capacity = 1_000_000;
    // The histories under measure hold about 100 MiB decoded (larry#764): none
    // may leave for room while a hot path is timed over it.
    configured.journal_bytes = 1 << 30;
    configured.run_capacity = 65_536;
    configured.max_runs_per_tick = 256;
    Ok(configured)
}

fn command(
    id: CommandId,
    tenant_id: TenantId,
    kind: CommandKind,
    body: impl Into<Vec<u8>>,
) -> Result<Command, Box<dyn std::error::Error>> {
    Ok(Command::new(
        id,
        tenant_id,
        Vec::new(),
        CommandContent::new(kind, body.into().into_boxed_slice()),
    )?)
}

fn idle_command(index: usize, tenant_id: TenantId) -> Result<Command, Box<dyn std::error::Error>> {
    let body = proposal(
        admitted(RunId::from_bytes, wide(index, 1)),
        tenant_id,
        admitted(OperationId::from_bytes, wide(index, 2)),
        &[],
        0,
        ReconciliationStrategy::Queryable,
    );
    command(
        admitted(CommandId::from_bytes, wide(index, 3)),
        tenant_id,
        CommandKind::Steer,
        lgwks_std::json::to_vec(&body)?,
    )
}

fn restore_journal(
    journal: Journal,
    owner: ScriptedOwner,
) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    let settings = bench_settings()?;
    let entries = journal.len();
    let started = Instant::now();
    let mut restored: TestRuntime = restore(settings, owner, clock()?, journal)?;
    let line = format!(
        "open-work-bench metric=restore entries={entries} us={:.1} peak_rss_kib={}\n",
        started.elapsed().as_secs_f64() * 1_000_000.0,
        rss_here()?,
    );
    std::io::stderr().lock().write_all(line.as_bytes())?;
    let epoch = restored.fence().epoch()?;
    restored.fence_mut().authenticate(epoch)?;
    Ok(restored)
}

fn recorded_runs(size: usize) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    let configured = bench_settings()?;
    let tenant_id = tenant(1);
    let mut runtime =
        lgwks_larry::runtime::Runtime::new(configured, ScriptedOwner::new(), clock()?)?;
    for index in 0..size {
        runtime.submit(idle_command(index, tenant_id)?)?;
        if index.saturating_add(1).is_multiple_of(BATCH) {
            runtime.tick()?;
        }
    }
    if !size.is_multiple_of(BATCH) {
        runtime.tick()?;
    }
    Ok(runtime)
}

fn worker(byte: u8) -> WorkerId {
    admitted(WorkerId::from_bytes, [byte; 16])
}

fn question_command(
    index: usize,
    tenant_id: TenantId,
) -> Result<(Command, Subject), Box<dyn std::error::Error>> {
    let run_id = admitted(RunId::from_bytes, wide(index, 11));
    let operation = admitted(OperationId::from_bytes, wide(index, 12));
    let work_digest = ContentDigest::over(&[b"larry216-work", &wide(index, 13)]);
    let subject = Subject::new(
        run_id,
        operation,
        work_digest,
        ContentDigest::over(&[b"larry216-schema"]),
    );
    let expires = std::time::SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(1_700_003_600))
        .ok_or("benchmark expiry overflow")?;
    let question = Question::new(subject, worker(0xA0), worker(1), expires, BTreeSet::new());
    let ask = command(
        admitted(CommandId::from_bytes, wide(index, 14)),
        tenant_id,
        CommandKind::Ask,
        lgwks_std::json::to_vec(&question)?,
    )?;
    Ok((ask, subject))
}

fn human(
    issuer: &lgwks_larry::runtime::protocol::PrincipalIssuer,
    tenant_id: TenantId,
) -> lgwks_larry::runtime::protocol::ProtocolOffer {
    support::human_as(issuer, tenant_id, worker(1))
}

/// `size` questions, each asked and rejected through the protocol door: a restore
/// judges every answer by the principal the door recorded for it (larry#486).
fn settled_questions(size: usize) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    let mut configured = bench_settings()?;
    configured.max_tenants = 1;
    let mut asking: TestRuntime =
        lgwks_larry::runtime::Runtime::new(configured, ScriptedOwner::new(), clock()?)?;
    let tenant_id = tenant(1);
    let offer = human(&asking.principal_issuer()?, tenant_id);
    for index in 0..size {
        let (ask, subject) = question_command(index, tenant_id)?;
        let answer = Answer::new(ask.id(), worker(1), subject, Decision::Reject);
        let answer = command(
            admitted(CommandId::from_bytes, wide(index, 15)),
            tenant_id,
            CommandKind::Answer,
            lgwks_std::json::to_vec(&answer)?,
        )?;
        asking.submit_protocol(&offer, ask, None)?;
        asking.submit_protocol(&offer, answer, None)?;
        if index.saturating_add(1).is_multiple_of(BATCH) {
            asking.tick()?;
        }
    }
    asking.tick()?;
    restore_journal(asking.into_journal(), ScriptedOwner::new())
}

/// The records one succeeded and closed effect leaves: its reservation, the
/// owner's answer and the receipt, each of which the next must match (larry#486).
fn closed_effect(
    journal: &mut Journal,
    tenant_id: TenantId,
    run_id: RunId,
    operation: OperationId,
) -> Result<(), Box<dyn std::error::Error>> {
    let scopes: BTreeSet<Scope> = [Scope::FileRead].into_iter().collect();
    let observed_at = std::time::SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(1_700_000_000))
        .ok_or("benchmark instant overflow")?;
    let valid_until = observed_at
        .checked_add(Duration::from_secs(3_600))
        .ok_or("benchmark validity overflow")?;
    let intent = EffectIntent::new(
        admitted(EffectId::from_bytes, *operation.as_bytes()),
        operation,
        run_id,
        tenant_id,
        ReconciliationStrategy::Queryable,
        SecurityEpoch::INITIAL,
    );
    let pinned = PinnedInputs::new(
        EffectRequest::new(
            operation,
            scopes.clone(),
            1,
            BudgetUnit::Requests,
            observed_at,
        )?,
        PolicySnapshot::new(1, scopes.clone()),
        BudgetSnapshot::new(1_000_000, BudgetUnit::Requests),
        CapabilitySnapshot::new(scopes),
        ValiditySnapshot::new(valid_until),
    );
    let authorized = ReplayRecord::new(pinned, replay::Decision::Authorized);
    let outcome = EffectOutcome::Succeeded { operation };
    let receipt =
        TerminalReceipt::publish(operation, run_id, tenant_id, TerminalDisposition::Succeeded);
    let records = [
        (
            EventKind::EffectIntentRecorded,
            lgwks_std::json::to_vec(&IntentPayload::new(intent, authorized))?,
        ),
        (
            EventKind::EffectOutcomeRecorded,
            lgwks_std::json::to_vec(&OutcomePayload::new(intent, outcome, 1))?,
        ),
        (
            EventKind::TerminalReceiptPublished,
            lgwks_std::json::to_vec(&ReceiptPayload::new(receipt))?,
        ),
    ];
    for (sequence, (kind, payload)) in (0_u64..).zip(records) {
        journal.record(Event::new(
            tenant_id,
            run_id,
            EventSequence::new(sequence),
            Vec::new(),
            kind,
            payload.into_boxed_slice(),
        )?)?;
    }
    Ok(())
}

fn receipts(size: usize) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    let mut journal = Journal::new(1_000_000)?;
    let tenant_id = tenant(1);
    for index in 0..size {
        let run_id = admitted(RunId::from_bytes, wide(index, 21));
        let operation = admitted(OperationId::from_bytes, wide(index, 22));
        closed_effect(&mut journal, tenant_id, run_id, operation)?;
    }
    let outcomes: Vec<_> = (0..SAMPLES)
        .map(|index| {
            let sample = size.checked_add(index).ok_or("sample identity overflow")?;
            Ok::<_, Box<dyn std::error::Error>>(EffectOutcome::Succeeded {
                operation: admitted(OperationId::from_bytes, wide(sample, 42)),
            })
        })
        .collect::<Result<_, _>>()?;
    restore_journal(journal, ScriptedOwner::scripted(outcomes))
}
/// Reads the calling process's resident set through the shared probe.
fn rss_here() -> Result<u64, Box<dyn std::error::Error>> {
    rss_kib(&std::process::id().to_string())
}

/// The sampler reads the process it runs in: a live pid has a resident set in KiB, and a pid no
/// process holds is an error, like a `ps` that reports nothing (larry#415). It lives here, in
/// the one binary that samples per operation, not in `support`, which every binary mounts.
#[test]
fn rss_kib_names_the_calling_process() -> Result<(), Box<dyn std::error::Error>> {
    let rss = rss_here()?;
    assert!(
        rss > 0 && rss < 10_000_000,
        "a test process holds KiB, not bytes and not nothing: {rss}"
    );
    assert!(
        rss_kib("999999999").is_err(),
        "a pid no process holds is refused"
    );
    Ok(())
}

fn percentile(samples: &[Duration], rank: usize) -> Result<f64, Box<dyn std::error::Error>> {
    let position = samples
        .len()
        .checked_mul(rank)
        .ok_or("percentile overflow")?
        .div_ceil(100)
        .saturating_sub(1);
    Ok(samples
        .get(position)
        .ok_or("no benchmark samples")?
        .as_secs_f64()
        * 1_000_000.0)
}

fn measure(
    size: usize,
    metric: &str,
    mut operation: impl FnMut(usize) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut samples = Vec::with_capacity(SAMPLES);
    let mut peak_rss = 0_u64;
    for (index, nth) in (0..SAMPLES).zip(1_u64..) {
        let started = Instant::now();
        operation(index)?;
        samples.push(started.elapsed());
        if rss::due(nth, u64::try_from(SAMPLES)?) {
            peak_rss = peak_rss.max(rss_here()?);
        }
    }
    samples.sort();
    let line = format!(
        "open-work-bench runs={size} metric={metric} samples={SAMPLES} p50_us={:.1} p95_us={:.1} p99_us={:.1} peak_rss_kib={peak_rss}\n",
        percentile(&samples, 50)?,
        percentile(&samples, 95)?,
        percentile(&samples, 99)?,
    );
    std::io::stderr().lock().write_all(line.as_bytes())?;
    Ok(())
}

/// How many of the open runs of the cancellation drive are cancelled.
const CANCELLING: usize = 1_000;

/// `size` runs that each hold one effect nothing can resolve, the first
/// [`CANCELLING`] of them cancelled, so they stay `Cancelling` (larry#839).
fn cancelling_runs(size: usize) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    let mut configured = bench_settings()?;
    configured.max_tenants = 1;
    let tenant_id = tenant(1);
    let mut runtime: TestRuntime =
        lgwks_larry::runtime::Runtime::new(configured, ScriptedOwner::new(), clock()?)?;
    let body = |index: usize| {
        proposal(
            admitted(RunId::from_bytes, wide(index, 51)),
            tenant_id,
            admitted(OperationId::from_bytes, wide(index, 52)),
            &[Scope::FileRead],
            1,
            ReconciliationStrategy::Queryable,
        )
    };
    for index in 0..size {
        let id = admitted(CommandId::from_bytes, wide(index, 53));
        runtime.submit(submit(id, &body(index))?)?;
        if index.saturating_add(1).is_multiple_of(BATCH) {
            runtime.tick()?;
        }
    }
    runtime.tick()?;
    for index in 0..CANCELLING.min(size) {
        runtime.submit(command(
            admitted(CommandId::from_bytes, wide(index, 54)),
            tenant_id,
            CommandKind::Cancel,
            lgwks_std::json::to_vec(&body(index))?,
        )?)?;
        if index.saturating_add(1).is_multiple_of(BATCH) {
            runtime.tick()?;
        }
    }
    // The reconciliation budget is spent, so a later tick only holds them.
    for _ in 0..8 {
        runtime.tick()?;
    }
    Ok(runtime)
}

/// A tick with a thousand runs held `Cancelling`, as the open effects grow.
#[test]
fn a_tick_with_cancelling_runs_prints_its_cost() -> Result<(), Box<dyn std::error::Error>> {
    for size in [1_000_usize, 5_000, 10_000] {
        let mut runtime = cancelling_runs(size)?;
        let first = admitted(RunId::from_bytes, wide(0, 51));
        assert_eq!(
            runtime.projection().run_state(first),
            Some(lgwks_larry::contracts::state::RunState::Cancelling),
            "the drive holds its cancelled runs"
        );
        measure(size, "tick-cancelling", |_| {
            runtime.tick()?;
            Ok(())
        })?;
    }
    Ok(())
}

/// What one identity of a ten MiB payload costs: the owner takes it at the
/// display, the door and every reach (larry#481). The `runs` column is the bytes.
#[test]
fn a_ten_mib_payload_identity_prints_its_cost() -> Result<(), Box<dyn std::error::Error>> {
    let payload = vec![7_u8; 10 * 1_048_576];
    measure(payload.len(), "payload-identity-bytes", |_| {
        std::hint::black_box(PayloadHasher::start().chunk(&payload)?.finish());
        Ok(())
    })
}

/// Measures the three public hot paths at every size required by #216.
#[test]
fn open_work_benchmark_prints_all_required_percentiles() -> Result<(), Box<dyn std::error::Error>> {
    for size in [1_usize, 1_000, MAX_BENCH_RUNS] {
        let mut tick_runtime = recorded_runs(size)?;
        let tenant_id = tenant(1);
        let open_index = size.checked_add(1).ok_or("open identity overflow")?;
        let open_body = proposal(
            admitted(RunId::from_bytes, wide(open_index, 31)),
            tenant_id,
            admitted(OperationId::from_bytes, wide(open_index, 32)),
            &[Scope::FileRead],
            1,
            ReconciliationStrategy::Queryable,
        );
        tick_runtime.submit(submit(
            admitted(CommandId::from_bytes, wide(open_index, 33)),
            &open_body,
        )?)?;
        tick_runtime.tick()?;
        measure(size, "tick", |_| {
            tick_runtime.tick()?;
            Ok(())
        })?;

        let mut ask_runtime = settled_questions(size)?;
        let offer = human(&ask_runtime.principal_issuer()?, tenant_id);
        measure(size, "ask", |index| {
            let ask_index = size.checked_add(index).ok_or("ask identity overflow")?;
            let (ask, _) = question_command(ask_index, tenant_id)?;
            ask_runtime.submit_protocol(&offer, ask, None)?;
            Ok(())
        })?;

        let mut receipt_runtime = receipts(size)?;
        measure(size, "receipt", |index| {
            let sample = size.checked_add(index).ok_or("receipt identity overflow")?;
            let body = proposal(
                admitted(RunId::from_bytes, wide(sample, 41)),
                tenant_id,
                admitted(OperationId::from_bytes, wide(sample, 42)),
                &[Scope::FileRead],
                1,
                ReconciliationStrategy::Queryable,
            );
            receipt_runtime.submit(submit(
                admitted(CommandId::from_bytes, wide(sample, 43)),
                &body,
            )?)?;
            receipt_runtime.tick()?;
            Ok(())
        })?;
    }
    Ok(())
}
