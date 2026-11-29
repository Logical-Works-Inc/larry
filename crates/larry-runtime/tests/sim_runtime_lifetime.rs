//! larry#489: a runtime's lifetime is not capped by its history.
//!
//! A sealed terminal run is retired: its entries leave the journal and its view
//! leaves the projection, a bounded checkpoint keeps what still refuses a
//! replay, and a durable journal compacts into a successor file. Every drive is
//! a seeded simulation over a virtual clock.

#[path = "../../../tests/support/ps.rs"]
mod ps;
mod support;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use larry_contracts::authority::Scope;
use larry_contracts::command::{Command, CommandAcceptance, CommandContent, CommandKind};
use larry_contracts::effect::ReconciliationStrategy;
use larry_contracts::ids::{CommandId, ContentDigest, OperationId, RunId, TenantId, WorkerId};
use larry_contracts::state::RunState;
use larry_runtime::consumer::{ConsumerCursor, ConsumerLimits, CursorError};
use larry_runtime::error::RuntimeError;
use larry_runtime::journal::{Journal, JournalEntry};
use larry_runtime::owner::fixture::ScriptedOwner;
use larry_runtime::projection::ProjectionBackend;
use larry_runtime::protocol::{ProtocolCapability, ProtocolOffer, ProtocolVersionRange};
use larry_runtime::runtime::{Question, Runtime, RuntimeSettings, Subject, TickReport, restore};
use support::temp_dir::TempDir;
use support::{Client, TestRuntime, clock, epoch, proposal, settings, submit, succeeded, tenant};

/// A fallible simulation.
type Sim<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Sixteen bytes that order by `index`, as a time-ordered id does.
fn ordered(index: u64, tag: u8) -> [u8; 16] {
    let mut bytes = [tag; 16];
    for (slot, byte) in bytes.iter_mut().zip(index.to_be_bytes()) {
        *slot = byte;
    }
    bytes
}

/// The `index`th run.
fn run_of(index: u64) -> RunId {
    RunId::from_bytes(ordered(index, 1))
}

/// The `index`th operation.
fn operation_of(index: u64) -> OperationId {
    OperationId::from_bytes(ordered(index, 2))
}

/// The `index`th command identity.
fn command_of(index: u64) -> CommandId {
    CommandId::from_bytes(ordered(index, 3))
}

/// One command under `holder` naming a run, an operation and an identity.
fn work(holder: TenantId, id: u64, run: u64, operation: u64) -> Sim<Command> {
    let body = proposal(
        run_of(run),
        holder,
        operation_of(operation),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    submit(command_of(id), &body)
}

/// The `index`th command: one run of its own.
fn command(holder: TenantId, index: u64) -> Sim<Command> {
    work(holder, index, index, index)
}

/// A run that stays open when its owner has nothing scripted: every retry of
/// its safe-to-repeat effect reports unknown until the attempts run out.
fn open_run(holder: TenantId, index: u64) -> Sim<Command> {
    let body = proposal(
        run_of(index),
        holder,
        operation_of(index),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::IdempotentRetrySafe,
    );
    submit(command_of(index), &body)
}

/// Settings for a runtime holding `runs` runs.
fn holding(runs: usize) -> Sim<RuntimeSettings> {
    let mut settings = settings(&[Scope::FileRead], &[Scope::FileRead], 10_000_000)?;
    settings.run_capacity = runs;
    settings.offline_dispatch_bound = u32::MAX;
    Ok(settings)
}

/// An owner that reports success for each of `operations`, in that order.
fn succeeding(operations: impl Iterator<Item = u64>) -> ScriptedOwner {
    ScriptedOwner::scripted(operations.map(|index| succeeded(operation_of(index))))
}

/// Submits `command` and ticks once.
fn one(runtime: &mut TestRuntime, command: Command) -> Sim<TickReport> {
    runtime.submit(command)?;
    Ok(runtime.tick()?)
}

/// Runs the `index`th command to its sealed receipt.
fn complete(runtime: &mut TestRuntime, holder: TenantId, index: u64) -> Sim {
    let report = one(runtime, command(holder, index)?)?;
    assert!(report.refused().is_empty(), "run {index}: {report:?}");
    assert_eq!(report.receipts().len(), 1, "run {index} is sealed");
    Ok(())
}

/// Resident KiB of this process.
fn resident() -> Sim<u64> {
    let pid = std::process::id().to_string();
    let (_, rss) = ps::sample(&pid).ok_or("ps reported no rss")?;
    Ok(rss)
}

/// A hundred thousand runs, one after another, on one runtime: none is refused,
/// the journal stays within a few run tables of history, and resident memory
/// after ninety thousand more runs is what it was after ten thousand.
#[test]
fn sim_a_hundred_thousand_sequential_runs_on_one_runtime() -> Sim {
    let holder = tenant(1);
    let mut runtime: TestRuntime = Runtime::new(holding(256)?, succeeding(1..=100_000), clock()?)?;
    let mut early = 0_u64;
    let mut longest = 0_usize;
    let mut widest = 0_usize;
    for index in 1..=100_000_u64 {
        complete(&mut runtime, holder, index)?;
        longest = longest.max(runtime.journal().len());
        widest = widest.max(runtime.journal().bytes());
        if index == 10_000 {
            early = resident()?;
        }
    }
    let late = resident()?;
    writeln!(
        std::io::stdout().lock(),
        "larry#489: rss {early} KiB at 10k runs, {late} KiB at 100k, at most {longest} entries and {widest} bytes"
    )?;
    assert!(longest <= 4_000, "the journal held {longest} entries");
    assert!(widest <= 2_000_000, "the journal held {widest} bytes");
    assert!(runtime.projection().run_count() <= 256);
    assert_eq!(runtime.owner().dispatched().len(), 100_000);
    assert_eq!(
        runtime.remaining_budget(holder),
        10_000_000 - 100_000,
        "retiring a run refunds nothing"
    );
    assert!(
        late <= early.saturating_add(16 * 1024),
        "resident memory grew with history: {early} KiB to {late} KiB"
    );
    Ok(())
}

/// Sealed history is retired before the byte ceiling; open work that does not
/// fit is refused typed, and the journal never holds more than the ceiling.
#[test]
fn a_journal_at_its_byte_ceiling_refuses_typed() -> Sim {
    let holder = tenant(1);
    let mut tight = holding(1_024)?;
    tight.journal_bytes = 16_384;
    let mut runtime: TestRuntime = Runtime::new(tight.clone(), succeeding(1..=100), clock()?)?;
    for index in 1..=100_u64 {
        complete(&mut runtime, holder, index)?;
        assert!(runtime.journal().bytes() <= 16_384);
    }
    let mut full: TestRuntime = Runtime::new(tight, ScriptedOwner::new(), clock()?)?;
    let mut refused = None;
    for index in 1..=100_u64 {
        let command = open_run(holder, index)?;
        if let Err(error) = full.submit(command).and_then(|_| full.tick()) {
            refused = Some(error);
            break;
        }
    }
    assert!(
        matches!(
            refused,
            Some(RuntimeError::JournalBytesFull { ceiling: 16_384 })
        ),
        "{refused:?}"
    );
    assert!(full.journal().bytes() <= 16_384);
    Ok(())
}

/// A retired run still refuses its replayed command, a foreign tenant, a reuse
/// of its command id and of its operation id, and once it is forgotten the
/// tenant's watermark still refuses it.
#[test]
fn sim_a_retired_run_still_refuses_a_replay_and_a_reuse() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let other = tenant(2);
        let base = seed.saturating_mul(100).saturating_add(10);
        let mut runtime: TestRuntime =
            Runtime::new(holding(2)?, succeeding(base..base + 12), clock()?)?;
        for index in base..base + 3 {
            complete(&mut runtime, holder, index)?;
        }
        assert_eq!(
            runtime.projection().run_state(run_of(base)),
            None,
            "retired"
        );

        let replay = runtime.submit(command(holder, base)?);
        assert!(
            matches!(replay, Err(RuntimeError::RunRetired { run }) if run == run_of(base)),
            "{replay:?}"
        );
        let trespass = runtime.submit(work(other, 900, base, 900)?);
        assert!(
            matches!(trespass, Err(RuntimeError::RunTenantMismatch { .. })),
            "{trespass:?}"
        );
        let conflicting = runtime.submit(work(holder, base, 901, 901)?);
        assert!(
            matches!(conflicting, Err(RuntimeError::RunRetired { .. })),
            "{conflicting:?}"
        );
        let doubled = one(&mut runtime, work(holder, 902, base + 50, base)?)?;
        assert!(
            matches!(
                doubled.refused(),
                [(_, RuntimeError::DuplicateOperation { .. })]
            ),
            "{doubled:?}"
        );
        assert_eq!(runtime.owner().dispatched().len(), 3, "nothing ran again");

        // Enough later runs that the first is forgotten.
        for index in base + 3..base + 12 {
            complete(&mut runtime, holder, index)?;
        }
        let late = runtime.submit(command(holder, base)?);
        assert!(
            matches!(late, Err(RuntimeError::RunRetired { .. })),
            "a forgotten run is behind the watermark: {late:?}"
        );
        assert_eq!(runtime.owner().dispatched().len(), 12, "nothing ran again");
        // The watermark is the tenant's own: another tenant may use an id
        // below it.
        let theirs = one(&mut runtime, work(other, 903, 1, 903)?)?;
        assert!(theirs.refused().is_empty(), "{theirs:?}");
    }
    Ok(())
}

/// An `Ask` about the `index`th run's work, and the client with a human at it.
fn question(holder: TenantId, index: u64) -> Sim<(ProtocolOffer, Command)> {
    let subject = Subject::new(
        run_of(index),
        operation_of(index),
        command(holder, index)?.content().digest(),
        ContentDigest::over(&[b"larry/question"]),
    );
    let respondent = WorkerId::from_bytes([1; 16]);
    let expires = epoch()?
        .checked_add(Duration::from_secs(600))
        .ok_or("fixture expiry overflow")?;
    let body = Question::new(
        subject,
        WorkerId::from_bytes([2; 16]),
        respondent,
        expires,
        [Scope::FileRead].into_iter().collect(),
    );
    let human = ProtocolOffer::new(
        holder,
        ProtocolVersionRange::new(1, 1),
        [
            ProtocolCapability::SubmitCommand,
            ProtocolCapability::HumanQuestion,
        ]
        .into_iter()
        .collect(),
        false,
        false,
    )
    .authenticated(respondent);
    let content = CommandContent::new(
        CommandKind::Ask,
        lgwks_std::json::to_vec(&body)?.into_boxed_slice(),
    );
    let id = command_of(index.saturating_add(500));
    let asked = Command::new(id, holder, Vec::new(), content)?;
    Ok((human, asked))
}

/// A run a pending question tracks in `Draft` is not sealed: it stays when the
/// table fills, and the finished run beside it retires.
#[test]
fn sim_a_run_with_a_pending_question_is_never_retired() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let asked = seed.saturating_mul(10).saturating_add(1);
        let done = asked.saturating_add(1);
        let mut runtime: TestRuntime =
            Runtime::new(holding(2)?, succeeding(done..=done), clock()?)?;
        let (human, ask) = question(holder, asked)?;
        runtime.submit_protocol(&human, ask, None)?;
        runtime.tick()?;
        complete(&mut runtime, holder, done)?;
        runtime.tick()?;
        let projection = runtime.projection();
        assert_eq!(projection.run_state(run_of(asked)), Some(RunState::Draft));
        assert_eq!(projection.run_state(run_of(done)), None, "retired");
    }
    Ok(())
}

/// A finished run with a command still pending is not retired from under it:
/// the command is judged against the finished run and nothing runs again.
#[test]
fn sim_a_finished_run_with_a_pending_command_is_never_retired() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let first = seed.saturating_mul(10).saturating_add(1);
        let second = first.saturating_add(1);
        let mut runtime: TestRuntime =
            Runtime::new(holding(1)?, succeeding(first..=second), clock()?)?;
        complete(&mut runtime, holder, first)?;
        runtime.submit(work(holder, second, first, second)?)?;
        let report = runtime.tick()?;
        assert_eq!(report.refused().len(), 1, "{report:?}");
        assert_eq!(runtime.owner().dispatched().len(), 1, "nothing ran again");
        assert_eq!(
            runtime.projection().run_state(run_of(first)),
            Some(RunState::Completed)
        );
    }
    Ok(())
}

/// Every fact `holder` can read from `cursor`, by journal sequence, and the
/// cursor after the last one.
fn read_from(
    runtime: &mut TestRuntime,
    holder: TenantId,
    cursor: Option<ConsumerCursor>,
) -> Sim<(BTreeMap<usize, JournalEntry>, ConsumerCursor)> {
    let mut consumer = runtime.subscribe(holder, cursor, ConsumerLimits::default())?;
    let mut seen = BTreeMap::new();
    loop {
        let page = runtime.consumer_page(holder, &mut consumer)?;
        for record in page.records() {
            seen.insert(record.sequence(), record.entry().clone());
        }
        if page.caught_up() {
            return Ok((seen, consumer.cursor()));
        }
    }
}

/// A retirement takes facts a consumer has not read: its cursor is refused
/// rather than skipping them, and no sequence is ever given to a second fact,
/// before or after a restart (E35).
#[test]
fn sim_a_retirement_never_skips_or_renumbers_a_consumers_facts() -> Sim {
    let guard = TempDir::new()?;
    let path = guard.path().join("consumed.journal");
    let holder = tenant(1);
    // One attempt: the open run reaches its owner once and never again.
    let mut once = holding(4)?;
    once.max_effect_attempts = 1;
    let mut script = vec![support::unknown(operation_of(1))];
    script.extend((2..=4).map(|index| succeeded(operation_of(index))));
    let journal = Journal::open(&path, once.journal_capacity)?;
    let mut runtime: TestRuntime =
        restore(once, ScriptedOwner::scripted(script), clock()?, journal)?;
    one(&mut runtime, open_run(holder, 1)?)?;
    let (first, cursor) = read_from(&mut runtime, holder, None)?;
    for index in 2..=4_u64 {
        complete(&mut runtime, holder, index)?;
    }
    let unread = read_from(&mut runtime, holder, None)?.0;
    runtime.tick()?;
    assert_eq!(runtime.projection().run_count(), 1, "three runs left");
    let stale = runtime
        .subscribe(holder, Some(cursor), ConsumerLimits::default())
        .map(|_| ());
    assert_eq!(stale, Err(CursorError::StaleCursor), "unread facts left");

    let (kept, _) = read_from(&mut runtime, holder, None)?;
    assert!(kept.len() < unread.len());
    for (sequence, entry) in &kept {
        for earlier in [&first, &unread] {
            if let Some(known) = earlier.get(sequence) {
                assert_eq!(known, entry, "sequence {sequence} names one fact");
            }
        }
    }
    drop(runtime);
    let mut again = restored(&path)?;
    assert_eq!(read_from(&mut again, holder, None)?.0, kept);
    Ok(())
}

/// The journal at `path` restored over an owner with nothing scripted.
fn restored(path: &Path) -> Sim<TestRuntime> {
    let journal = Journal::open(path, holding(4)?.journal_capacity)?;
    Ok(restore(
        holding(4)?,
        ScriptedOwner::new(),
        clock()?,
        journal,
    )?)
}

/// A durable retirement reaches the file: a restart reads the same retired
/// refusals, the same open run and the same budget, and a kill that cuts the
/// retirement at any length never runs or refunds a sealed effect.
#[test]
fn sim_a_durable_retirement_restores_the_same_answers() -> Sim {
    let guard = TempDir::new()?;
    let path = guard.path().join("lifetime.journal");
    let holder = tenant(1);
    let journal = Journal::open(&path, holding(4)?.journal_capacity)?;
    let mut runtime: TestRuntime = restore(holding(4)?, succeeding(2..=4), clock()?, journal)?;
    for index in 2..=4_u64 {
        complete(&mut runtime, holder, index)?;
    }
    // The script is spent, so this run's owner only ever reports unknown.
    one(&mut runtime, open_run(holder, 1)?)?;
    let before = std::fs::read(&path)?.len();
    // The table is full, so an idle tick retires the three sealed runs.
    runtime.tick()?;
    assert_eq!(runtime.projection().run_count(), 1);
    let budget = runtime.remaining_budget(holder);
    let held = runtime.journal().len();
    drop(runtime);
    let whole = std::fs::read(&path)?;
    assert!(whole.len() > before, "the retirement reached the file");

    let mut again = restored(&path)?;
    assert_eq!(again.journal().len(), held);
    assert_eq!(again.remaining_budget(holder), budget);
    assert_eq!(again.projection().run_state(run_of(2)), None);
    assert_eq!(
        again.projection().run_state(run_of(1)),
        Some(RunState::Reconciling),
        "the open run survives the retirement"
    );
    let replay = again.submit(command(holder, 2)?);
    assert!(
        matches!(replay, Err(RuntimeError::RunRetired { .. })),
        "{replay:?}"
    );
    drop(again);

    for cut in (before..=whole.len()).step_by(7) {
        std::fs::write(&path, whole.get(..cut).ok_or("a prefix")?)?;
        let mut after = restored(&path)?;
        assert_eq!(after.remaining_budget(holder), budget, "cut {cut}");
        for index in 2..=4_u64 {
            // Retired, or still journaled: refused or a duplicate, never new.
            let replay = after.submit(command(holder, index)?);
            assert!(
                matches!(
                    replay,
                    Err(RuntimeError::RunRetired { .. }) | Ok(CommandAcceptance::DuplicateReplay)
                ),
                "cut {cut}: run {index} was taken again: {replay:?}"
            );
        }
        after.tick()?;
        assert!(
            after
                .owner()
                .dispatched()
                .iter()
                .all(|sent| *sent == operation_of(1)),
            "cut {cut}: a sealed effect was sent again"
        );
        assert!(
            after.projection().run_state(run_of(1)).is_some(),
            "cut {cut}: the open run is kept"
        );
    }
    Ok(())
}
