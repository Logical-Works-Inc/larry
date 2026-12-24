//! larry#489: a runtime's run table is not filled for life by finished runs.
//!
//! A run that can never act again is retired from a memory journal: its entries
//! leave the journal, its view leaves the projection, and what still answers for
//! it and refuses a replay of it is kept. Every drive is a seeded simulation over
//! a virtual clock.

use crate::support;

#[path = "sim_runtime_lifetime/answers.rs"]
mod answers;
#[path = "sim_runtime_lifetime/file.rs"]
mod file;
#[path = "sim_runtime_lifetime/quota.rs"]
mod quota;
use crate::rss;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::Duration;

use lgwks_larry::contracts::authority::{Scope, SecurityEpoch};
use lgwks_larry::contracts::command::{Command, CommandAcceptance, CommandContent, CommandKind};
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::contracts::ids::{
    CommandId, ContentDigest, OperationId, RunId, TenantId, WorkerId,
};
use lgwks_larry::contracts::state::RunState;
use lgwks_larry::runtime::consumer::{ConsumerCursor, ConsumerLimits, CursorError};
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::{Journal, JournalEntry, JournalKey};
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::ProjectionBackend;
use lgwks_larry::runtime::protocol::{
    PrincipalIssuer, ProtocolCapability, ProtocolOffer, ProtocolVersionRange,
};
use lgwks_larry::runtime::{
    Admission, Question, Runtime, RuntimeSettings, Subject, TickReport, restore,
};
use support::admitted::admitted;
use support::temp_dir::TempDir;
use support::{Client, TestRuntime, clock, epoch, proposal, settings, submit, succeeded, tenant};

/// A fallible simulation.
type Sim<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The most the resident set may grow from run 10,000 to run 100,000 (larry#786):
/// a retired run leaves no byte in memory, so what grows is the store's bounded
/// page cache and the fixture owner's own list of what it was sent. With the
/// answers in memory it grew by about 29,000 KiB.
const FLAT_KIB: u64 = 8_192;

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
    admitted(RunId::from_bytes, ordered(index, 1))
}

/// The `index`th operation.
fn operation_of(index: u64) -> OperationId {
    admitted(OperationId::from_bytes, ordered(index, 2))
}

/// The `index`th command identity.
fn command_of(index: u64) -> CommandId {
    admitted(CommandId::from_bytes, ordered(index, 3))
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

/// Whether the journal still holds a fact of the `index`th run.
fn holds(runtime: &TestRuntime, index: u64) -> bool {
    runtime
        .journal()
        .entries()
        .iter()
        .any(|entry| matches!(entry, JournalEntry::Event(event) if event.run() == run_of(index)))
}

/// The tenant, from sixteen, the seed gives the `index`th run (splitmix64).
fn drawn(seed: u64, index: u64) -> u8 {
    let mut mixed = seed.wrapping_add(index.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let [first, ..] = (mixed ^ (mixed >> 31)).to_be_bytes();
    (first % 16).saturating_add(1)
}

/// This process's resident set in KiB, from its own counters (larry#415).
fn resident() -> Sim<u64> {
    rss::rss_kib(&std::process::id().to_string())
}

/// A hundred thousand runs of sixteen tenants, one after another, on one
/// runtime: none is refused, the journal stays within a few run tables of
/// history, memory stays flat past the first ten thousand, no budget returns and
/// a retired run still answers whose it was and how it ended.
#[test]
fn sim_a_hundred_thousand_sequential_runs_on_one_runtime() -> Sim {
    let seed = 0x0489_u64;
    let mut shared = holding(64)?;
    shared.max_tenants = 16;
    let mut runtime: TestRuntime = Runtime::new(shared, succeeding(1..=100_000), clock()?)?;
    let mut longest = 0_usize;
    let mut spent: BTreeMap<u8, u64> = BTreeMap::new();
    let (mut early, mut peak) = (0_u64, 0_u64);
    for index in 1..=100_000_u64 {
        let byte = drawn(seed, index);
        complete(&mut runtime, tenant(byte), index)?;
        let runs = spent.entry(byte).or_insert(0);
        *runs = runs.saturating_add(1);
        longest = longest.max(runtime.journal().len());
        assert!(runtime.projection().run_count() <= 64, "run {index}");
        if index % 1_000 == 0 && rss::due(index, 10_000) {
            peak = peak.max(resident()?);
            if index == 10_000 {
                early = peak;
            }
        }
    }
    writeln!(
        std::io::stdout().lock(),
        "longest journal {longest} entries; rss peak {early} KiB at 10,000 runs and {peak} KiB \
         at 100,000"
    )?;
    assert!(longest <= 1_024, "the journal held {longest} entries");
    assert!(
        peak.saturating_sub(early) <= FLAT_KIB,
        "rss grew from {early} KiB to {peak} KiB over 90,000 runs"
    );
    assert_eq!(spent.len(), 16, "every tenant ran");
    for (byte, runs) in spent {
        assert_eq!(
            runtime.remaining_budget(tenant(byte)),
            10_000_000_u64.saturating_sub(runs),
            "retiring a run refunds nothing"
        );
    }
    assert_eq!(runtime.owner().dispatched().len(), 100_000);
    assert!(!holds(&runtime, 1), "the first run retired");
    let owner = drawn(seed, 1);
    assert_eq!(
        runtime.status(tenant(owner), run_of(1))?,
        Some(RunState::Completed)
    );
    let stranger = runtime.status(tenant(owner % 16 + 1), run_of(1));
    assert!(
        matches!(stranger, Err(RuntimeError::RunTenantMismatch { .. })),
        "{stranger:?}"
    );
    Ok(())
}

/// A memory journal taken right after a retiring tick, the process gone, restores
/// every sealed answer and every refusal, gives no budget back, runs nothing
/// again and stays fenced until the authority source is reached.
#[test]
fn sim_a_restore_after_a_retirement_keeps_what_retired_runs_answer() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let base = seed.saturating_mul(100).saturating_add(10);
        let next = base.saturating_add(1);
        let after = next.saturating_add(1);
        let mut runtime: TestRuntime =
            Runtime::new(holding(1)?, succeeding(base..=base), clock()?)?;
        complete(&mut runtime, holder, base)?;
        let left = runtime.remaining_budget(holder);
        runtime.tick()?;
        assert!(runtime.journal().is_empty(), "seed {seed}: all retired");

        let journal = runtime.into_journal();
        let mut restored: TestRuntime =
            restore(holding(2)?, succeeding(next..=after), clock()?, journal)?;
        assert_eq!(restored.remaining_budget(holder), left, "seed {seed}");
        assert_eq!(
            restored.status(holder, run_of(base))?,
            Some(RunState::Completed)
        );
        let replay = restored.submit(command(holder, base)?);
        assert!(
            matches!(replay, Err(RuntimeError::RunRetired { .. })),
            "seed {seed}: {replay:?}"
        );
        let trespass = restored.submit(work(tenant(2), 900, base, 900)?);
        assert!(
            matches!(trespass, Err(RuntimeError::RunTenantMismatch { .. })),
            "seed {seed}: {trespass:?}"
        );
        let fenced = one(&mut restored, command(holder, next)?)?;
        assert_eq!(fenced.fenced().len(), 1, "seed {seed}: {fenced:?}");
        assert!(restored.owner().dispatched().is_empty(), "seed {seed}");
        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        one(&mut restored, command(holder, after)?)?;
        // The fenced submission waited unreserved, so the contact sends it too (larry#1050).
        assert_eq!(
            restored.owner().dispatched(),
            [operation_of(next), operation_of(after)],
            "seed {seed}"
        );
    }
    Ok(())
}

/// A run that stayed in `Draft` with nothing to wait for retires like a finished
/// one and still answers `Draft`.
#[test]
fn sim_an_unasked_draft_run_retires_and_answers_draft() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let done = seed.saturating_mul(10).saturating_add(1);
        let refused = done.saturating_add(1);
        let mut runtime: TestRuntime =
            Runtime::new(holding(2)?, succeeding(done..=done), clock()?)?;
        complete(&mut runtime, holder, done)?;
        // The operation is taken, so this run is accepted and never started.
        one(&mut runtime, work(holder, refused, refused, done)?)?;
        assert!(holds(&runtime, refused), "seed {seed}");
        runtime.tick()?;
        assert!(!holds(&runtime, refused), "seed {seed}: retired");
        assert_eq!(
            runtime.status(holder, run_of(refused))?,
            Some(RunState::Draft)
        );
    }
    Ok(())
}

/// A retired run still refuses its replayed command, a foreign tenant, a reuse
/// of its command id and of its operation id.
#[test]
fn sim_a_retired_run_still_refuses_a_replay_and_a_reuse() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let other = tenant(2);
        let base = seed.saturating_mul(100).saturating_add(10);
        let mut runtime: TestRuntime =
            Runtime::new(holding(2)?, succeeding(base..base + 3), clock()?)?;
        for index in base..base + 3 {
            complete(&mut runtime, holder, index)?;
        }
        assert!(!holds(&runtime, base), "retired");
        let kept = runtime.submit(command(holder, base + 2)?)?;
        assert_eq!(kept, CommandAcceptance::DuplicateReplay, "a retained run");

        let replay = runtime.submit(command(holder, base)?);
        assert!(
            matches!(replay, Err(RuntimeError::RunRetired { run }) if run == run_of(base)),
            "{replay:?}"
        );
        // The same command identity naming other work, from its tenant and
        // from another.
        let reused = runtime.submit(work(holder, base, 901, 901)?);
        assert!(
            matches!(reused, Err(RuntimeError::RunRetired { .. })),
            "{reused:?}"
        );
        let stolen = runtime.submit(work(other, base, 904, 904)?);
        assert!(
            matches!(stolen, Err(RuntimeError::Command(_))),
            "{stolen:?}"
        );
        let trespass = runtime.submit(work(other, 900, base, 900)?);
        assert!(
            matches!(trespass, Err(RuntimeError::RunTenantMismatch { .. })),
            "{trespass:?}"
        );
        let more = runtime.submit(work(holder, 905, base, 905)?);
        assert!(
            matches!(more, Err(RuntimeError::RunRetired { .. })),
            "a new command for a retired run: {more:?}"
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
    }
    Ok(())
}

/// Nothing leaves while the table has room: a finished run keeps its view.
#[test]
fn sim_a_finished_run_stays_while_the_table_has_room() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let first = seed.saturating_mul(10).saturating_add(1);
        let mut runtime: TestRuntime =
            Runtime::new(holding(2)?, succeeding(first..=first), clock()?)?;
        complete(&mut runtime, holder, first)?;
        runtime.tick()?;
        assert_eq!(
            runtime.projection().run_state(run_of(first)),
            Some(RunState::Completed),
            "seed {seed}"
        );
    }
    Ok(())
}

/// Retiring a finished run leaves the open run beside it running: its safe
/// retry still reaches the owner.
#[test]
fn sim_a_retirement_leaves_open_work_retrying() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let done = seed.saturating_mul(10).saturating_add(1);
        let open = done.saturating_add(1);
        let mut bounded = holding(2)?;
        bounded.max_effect_attempts = 8;
        let mut runtime: TestRuntime = Runtime::new(bounded, succeeding(done..=done), clock()?)?;
        complete(&mut runtime, holder, done)?;
        one(&mut runtime, open_run(holder, open)?)?;
        let reaches = |runtime: &TestRuntime| {
            runtime
                .owner()
                .dispatched()
                .iter()
                .filter(|operation| **operation == operation_of(open))
                .count()
        };
        let before = reaches(&runtime);
        for _ in 0..3 {
            runtime.tick()?;
        }
        assert!(!holds(&runtime, done), "seed {seed}: retired");
        assert!(reaches(&runtime) > before, "seed {seed}: {before}");
    }
    Ok(())
}

/// An `Ask` about the `index`th run's work, and the client with a human at it.
fn question(
    issuer: &PrincipalIssuer,
    holder: TenantId,
    index: u64,
) -> Sim<(ProtocolOffer, Command)> {
    let subject = Subject::new(
        run_of(index),
        operation_of(index),
        command(holder, index)?.content().digest(),
        ContentDigest::over(&[b"larry/question"]),
    );
    let respondent = admitted(WorkerId::from_bytes, [1; 16]);
    let expires = epoch()?
        .checked_add(Duration::from_secs(600))
        .ok_or("fixture expiry overflow")?;
    let body = Question::new(
        subject,
        admitted(WorkerId::from_bytes, [2; 16]),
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
    .authenticated(issuer.authenticate(holder, respondent));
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
        let issuer = runtime.principal_issuer()?;
        let (human, ask) = question(&issuer, holder, asked)?;
        runtime.submit_protocol(&human, ask, None)?;
        runtime.tick()?;
        complete(&mut runtime, holder, done)?;
        runtime.tick()?;
        let projection = runtime.projection();
        assert_eq!(projection.run_state(run_of(asked)), Some(RunState::Draft));
        assert!(holds(&runtime, asked), "seed {seed}: the question waits");
        assert!(!holds(&runtime, done), "seed {seed}: retired");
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
/// rather than skipping them, no sequence is ever given to a second fact, and a
/// cursor taken afterwards resumes (E35).
#[test]
fn sim_a_retirement_never_skips_or_renumbers_a_consumers_facts() -> Sim {
    let holder = tenant(1);
    // One attempt: the open run reaches its owner once and never again.
    let mut once = holding(4)?;
    once.max_effect_attempts = 1;
    let mut script = vec![support::unknown(operation_of(1))];
    script.extend((2..=4).map(|index| succeeded(operation_of(index))));
    let mut runtime: TestRuntime = Runtime::new(once, ScriptedOwner::scripted(script), clock()?)?;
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

    let (kept, after) = read_from(&mut runtime, holder, None)?;
    assert!(kept.len() < unread.len());
    for (sequence, entry) in &kept {
        for earlier in [&first, &unread] {
            if let Some(known) = earlier.get(sequence) {
                assert_eq!(known, entry, "sequence {sequence} names one fact");
            }
        }
    }
    let resumed = read_from(&mut runtime, holder, Some(after))?.0;
    assert!(
        resumed.is_empty(),
        "a cursor taken after resumes: {resumed:?}"
    );
    Ok(())
}

/// larry#764: the journal counts the bytes it holds. At its quota a command is
/// refused typed with nothing written, a restore refuses the history under a
/// smaller quota and admits again under a larger one, and a quota outside its
/// range builds nothing.
#[test]
fn a_journal_at_its_byte_ceiling_refuses_typed() -> Sim {
    let quota = 8_192_usize;
    let held_to = |quota: usize| -> Sim<RuntimeSettings> {
        let mut bounded = holding(64)?;
        bounded.journal_bytes = quota;
        Ok(bounded)
    };
    for seed in 0..4_u64 {
        let holder = tenant(1);
        let mut runtime: TestRuntime =
            Runtime::new(held_to(quota)?, ScriptedOwner::new(), clock()?)?;
        // Pending commands never retire, so only the quota stops them.
        let mut index = seed.saturating_mul(1_000).saturating_add(1);
        let refusal = loop {
            match runtime.submit(command(holder, index)?) {
                Ok(_) => index = index.saturating_add(1),
                Err(error) => break error,
            }
        };
        // New work stops at four fifths of the quota (Cell 05).
        let line = quota - quota.div_euclid(5);
        assert!(
            matches!(refusal, RuntimeError::JournalBytesFull { limit, needed }
                if limit == line && needed > line),
            "seed {seed}: {refusal:?}"
        );
        let held = runtime.journal().len();
        let again = runtime.submit(command(holder, index)?);
        assert!(
            matches!(again, Err(RuntimeError::JournalBytesFull { .. })),
            "seed {seed}: {again:?}"
        );
        assert_eq!(
            runtime.journal().len(),
            held,
            "seed {seed}: nothing written"
        );

        let narrowed: Result<TestRuntime, _> = restore(
            held_to(quota.div_euclid(2))?,
            ScriptedOwner::new(),
            clock()?,
            runtime.journal().clone(),
        );
        assert!(
            matches!(narrowed, Err(RuntimeError::JournalBytesFull { .. })),
            "seed {seed}: a history past the quota is refused"
        );
        let journal = runtime.into_journal();
        let mut widened: TestRuntime =
            restore(held_to(quota * 2)?, ScriptedOwner::new(), clock()?, journal)?;
        let admitted = widened.submit(command(holder, index)?)?;
        assert_eq!(admitted, CommandAcceptance::Initial, "seed {seed}");
    }
    for outside in [0, (1_usize << 30) + 1] {
        let built: Result<TestRuntime, _> =
            Runtime::new(held_to(outside)?, ScriptedOwner::new(), clock()?);
        assert!(
            matches!(
                built,
                Err(RuntimeError::BadSetting {
                    name: "journal_bytes",
                    ..
                })
            ),
            "{outside} bytes"
        );
    }
    Ok(())
}

/// Many more runs than either journal ceiling holds, with a run table that never
/// fills: finished runs leave before the ceiling and no run is refused
/// (larry#764).
#[test]
fn sim_a_long_lived_runtime_outlives_both_journal_ceilings() -> Sim {
    let seed = 0x0764_u64;
    for (entries, quota) in [(200_usize, None), (65_536, Some(65_536_usize))] {
        let mut narrow = holding(1_024)?;
        narrow.max_tenants = 16;
        narrow.journal_capacity = entries;
        // Under the byte quota the history stays far inside the entry ceiling.
        let mut bound = entries;
        if let Some(quota) = quota {
            narrow.journal_bytes = quota;
            bound = 1_000;
        }
        let mut runtime: TestRuntime = Runtime::new(narrow, succeeding(1..=2_000), clock()?)?;
        let mut longest = 0_usize;
        for index in 1..=2_000_u64 {
            complete(&mut runtime, tenant(drawn(seed, index)), index)?;
            longest = longest.max(runtime.journal().len());
        }
        assert!(longest <= bound, "{quota:?}: {longest} entries");
        assert!(!holds(&runtime, 1), "{quota:?}: the first run retired");
        assert_eq!(
            runtime.status(tenant(drawn(seed, 1)), run_of(1))?,
            Some(RunState::Completed)
        );
        assert_eq!(runtime.owner().dispatched().len(), 2_000);
    }
    Ok(())
}

/// The key the journal files here are tagged under.
const JOURNAL_KEY: JournalKey = JournalKey::new([55; 32]);

/// A journal file keeps its open work: the rewrite that retires the finished run
/// beside it carries it over, a table full of open runs still refuses the next
/// one, and a process gone at that full table restores every open run.
#[cfg(unix)]
#[test]
fn sim_a_durable_journal_keeps_its_open_work() -> Sim {
    for seed in 0..4_u64 {
        let guard = TempDir::new()?;
        let path = guard.path().join("kept.journal");
        let holder = tenant(1);
        let done = seed.saturating_mul(10).saturating_add(1);
        let (open, later, refused) = (done + 1, done + 2, done + 3);
        let journal = Journal::open(&path, holding(2)?.journal_capacity, &JOURNAL_KEY)?;
        let mut runtime: TestRuntime =
            restore(holding(2)?, succeeding(done..=done), clock()?, journal)?;
        complete(&mut runtime, holder, done)?;
        one(&mut runtime, open_run(holder, open)?)?;
        one(&mut runtime, open_run(holder, later)?)?;
        assert!(!holds(&runtime, done), "seed {seed}: retired");
        let next = one(&mut runtime, command(holder, refused)?)?;
        assert!(
            matches!(next.refused(), [(_, RuntimeError::RunLimitReached { .. })]),
            "seed {seed}: {next:?}"
        );
        drop(runtime);
        let journal = Journal::open(&path, holding(2)?.journal_capacity, &JOURNAL_KEY)?;
        let restored: TestRuntime = restore(holding(2)?, ScriptedOwner::new(), clock()?, journal)?;
        for index in [open, later] {
            assert!(holds(&restored, index), "seed {seed}: run {index} is whole");
        }
        assert!(!holds(&restored, done), "seed {seed}: it stays retired");
    }
    Ok(())
}
