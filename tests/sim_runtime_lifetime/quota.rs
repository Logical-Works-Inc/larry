//! larry#764: the journal's byte quota and the reserve that keeps a full
//! journal from wedging the runtime.

use std::cell::Cell;
use std::time::Instant;

use lgwks_larry::contracts::authority::Grant;
use lgwks_larry::contracts::effect::{EffectIntent, TerminalReceipt};
use lgwks_larry::contracts::event::Event;
use lgwks_larry::contracts::replay::{EffectRequest, ReplayRecord};
use lgwks_larry::runtime::projection::{EffectPhase, FoldProjection};

use super::*;

/// One of four tenants for the `index`th command.
fn of_four(index: u64) -> Sim<TenantId> {
    Ok(tenant(u8::try_from(index % 4)?.saturating_add(1)))
}

/// A runtime of four tenants under `entries` journal entries and `bytes` bytes.
fn narrow(entries: usize, bytes: usize) -> Sim<RuntimeSettings> {
    let mut narrow = holding(1_024)?;
    narrow.max_tenants = 4;
    narrow.journal_capacity = entries;
    narrow.journal_bytes = bytes;
    Ok(narrow)
}

/// Admissions fill a journal only up to its reserve, so the tick still has room
/// for the facts that finish them: every admitted command completes and new work
/// is admitted again (larry#764).
#[test]
fn sim_a_journal_filled_by_admissions_still_finishes_every_admitted_command() -> Sim {
    // A tenth of either ceiling holds one run's facts.
    for (entries, bytes) in [(65_536_usize, 65_536_usize), (100, 1 << 27)] {
        for seed in 0..4_u64 {
            let first = seed.saturating_mul(1_000).saturating_add(1);
            let mut runtime: TestRuntime = Runtime::new(
                narrow(entries, bytes)?,
                succeeding(first..first + 1_000),
                clock()?,
            )?;
            let mut next = first;
            let refusal = loop {
                match runtime.submit(command(of_four(next)?, next)?) {
                    Ok(_) => next = next.saturating_add(1),
                    Err(error) => break error,
                }
            };
            assert!(
                matches!(
                    refusal,
                    RuntimeError::JournalBytesFull { .. } | RuntimeError::JournalFull { .. }
                ),
                "seed {seed}: {refusal:?}"
            );
            let admitted = usize::try_from(next - first)?;
            assert!(admitted > 8, "seed {seed}: {admitted} admitted");

            for _ in 0..admitted {
                runtime.tick()?;
            }
            assert_eq!(
                runtime.owner().dispatched().len(),
                admitted,
                "seed {seed}: {entries} entries"
            );
            for index in first..next {
                assert_eq!(
                    runtime.status(of_four(index)?, run_of(index))?,
                    Some(RunState::Completed),
                    "seed {seed}: run {index}"
                );
            }
            let again = runtime.submit(command(of_four(next)?, next)?)?;
            assert_eq!(again, CommandAcceptance::Initial, "seed {seed}");
        }
    }
    Ok(())
}

/// The most facts open work leaves in the journal when a retirement folds it: in
/// a drive that finishes each run before the next, one command waiting.
const OPEN_FACTS: usize = 1;

/// The most runs the quota's journal holds, so the most one retirement can let
/// go or the view can answer, however many runs came before.
const QUOTA_RUNS: usize = 64;

/// A hundred thousand runs of four tenants under a byte quota alone: the run
/// table never fills, finished runs leave before the quota, memory stays flat
/// past the first ten thousand, and so does the work of a retirement (larry#800).
/// In every block of 10,000 runs each retirement folds only what is open, lets go
/// no more than the quota holds, and the view answers no run it does not track.
/// The work is counted, never timed: the block times are only printed.
fn counted_lifetime(seed: u64, bytes: usize) -> Sim {
    let holder = |index| tenant((drawn(seed, index) % 4).saturating_add(1));
    let mut runtime: Runtime<Probed, ScriptedOwner> =
        Runtime::new(narrow(65_536, bytes)?, succeeding(1..=100_000), clock()?)?;
    let mut longest = 0_usize;
    let (mut early, mut peak) = (0_u64, 0_u64);
    let mut blocks: Vec<(Touched, usize)> = Vec::with_capacity(10);
    let mut millis: Vec<u128> = Vec::with_capacity(10);
    let mut began = Instant::now();
    for index in 1..=100_000_u64 {
        runtime.submit(command(holder(index), index)?)?;
        let report = runtime.tick()?;
        assert_eq!(report.receipts().len(), 1, "seed {seed}: run {index}");
        longest = longest.max(runtime.journal().len());
        if index % 1_000 == 0 && rss::due(index, 10_000) {
            peak = peak.max(resident()?);
            if index == 10_000 {
                early = peak;
            }
        }
        if index % 10_000 == 0 {
            millis.push(began.elapsed().as_millis());
            let view = runtime.projection();
            let answered = (1..=index)
                .filter(|&run| view.run_state(run_of(run)).is_some())
                .count();
            assert_eq!(
                answered,
                view.run_count(),
                "seed {seed}: at run {index} the view answers runs it does not track"
            );
            blocks.push((TOUCHED.with(Cell::take), answered));
            began = Instant::now();
        }
    }
    writeln!(
        std::io::stdout().lock(),
        "byte quota, seed {seed}: ms for each block of 10,000 runs {millis:?} (not asserted)"
    )?;
    assert_eq!(blocks.len(), 10, "seed {seed}");
    let (first, _) = *blocks.first().ok_or("no block")?;
    assert!(first.retirements > 0, "seed {seed}: nothing retired");
    for (block, &(touched, answered)) in blocks.iter().enumerate() {
        writeln!(
            std::io::stdout().lock(),
            "byte quota, seed {seed}, block {block}: {touched:?}, {answered} runs answered"
        )?;
        // Bounded by what is open and what one quota holds.
        assert!(
            touched.folded <= OPEN_FACTS
                && touched.kept <= OPEN_FACTS
                && touched.left <= QUOTA_RUNS
                && answered <= QUOTA_RUNS,
            "seed {seed}, block {block}: {touched:?}, {answered} answered"
        );
        // Flat: every block's retirements are the first block's, one more or
        // less for where a block's edge falls.
        assert!(
            (touched.folded, touched.kept, touched.left) == (first.folded, first.kept, first.left)
                && touched.retirements.abs_diff(first.retirements) <= 1,
            "seed {seed}, block {block}: {touched:?} against {first:?}"
        );
    }
    writeln!(
        std::io::stdout().lock(),
        "byte quota, seed {seed}: longest journal {longest} entries; rss peak {early} KiB at \
         10,000 runs and {peak} KiB at 100,000"
    )?;
    assert!(longest <= 1_000, "the journal held {longest} entries");
    assert!(
        peak.saturating_sub(early) <= FLAT_KIB,
        "rss grew from {early} KiB to {peak} KiB over 90,000 runs"
    );
    assert_eq!(
        runtime.owner().dispatched().len(),
        100_000,
        "seed {seed}: each run reached its owner once"
    );
    assert_eq!(
        runtime.status(holder(1), run_of(1))?,
        Some(RunState::Completed),
        "seed {seed}: the first run still answers"
    );
    Ok(())
}

/// The first seed, under a 64 KiB quota.
#[test]
fn sim_a_hundred_thousand_runs_under_the_byte_quota_stay_flat() -> Sim {
    counted_lifetime(0, 65_536)
}

/// The second seed, under an 80 KiB quota: other tenants, other retirements. Its
/// own test, so the two lifetimes run side by side.
#[test]
fn sim_a_wider_byte_quota_keeps_a_retirement_flat_too() -> Sim {
    counted_lifetime(1, 81_920)
}

/// The view a retirement leaves behind answers every run as a fresh fold of the
/// journal it retired into does, tenants and reservations included (larry#800).
#[test]
fn sim_the_view_after_retirements_answers_as_a_fresh_fold_does() -> Sim {
    for seed in 0..8_u64 {
        let bytes = 65_536_usize.saturating_add(usize::try_from(seed)?.saturating_mul(1_024));
        let mut runtime: TestRuntime =
            Runtime::new(narrow(65_536, bytes)?, succeeding(1..=200), clock()?)?;
        let mut retirements = 0_u32;
        for index in 1..=200_u64 {
            let before = runtime.journal().len();
            complete(&mut runtime, tenant(drawn(seed, index) % 4 + 1), index)?;
            if runtime.journal().len() < before {
                retirements += 1;
            }
            let mut fresh = FoldProjection::new(1_024);
            fresh.rebuild(runtime.journal())?;
            let view = runtime.projection();
            assert_eq!(view.run_ids(), fresh.run_ids(), "seed {seed}: run {index}");
            for run in (1..=index).map(run_of) {
                assert_eq!(
                    (view.run_state(run), view.run_tenant(run)),
                    (fresh.run_state(run), fresh.run_tenant(run)),
                    "seed {seed}: {run:?} after run {index}"
                );
            }
            assert_eq!(
                view.reserved_by_tenant(),
                fresh.reserved_by_tenant(),
                "seed {seed}: run {index}"
            );
        }
        assert!(retirements > 0, "seed {seed}: nothing retired");
    }
    Ok(())
}

/// New work is admitted exactly up to four fifths of each ceiling.
#[test]
fn sim_new_work_is_admitted_exactly_up_to_the_reserve_line() -> Sim {
    let holder = tenant(1);
    // A quota too small for anything names the command's size.
    let mut runtime: TestRuntime =
        Runtime::new(narrow(65_536, 2)?, ScriptedOwner::new(), clock()?)?;
    let refused = runtime.submit(command(holder, 1)?);
    let Err(RuntimeError::JournalBytesFull { limit: 2, needed }) = refused else {
        return Err(format!("{refused:?}").into());
    };
    // The smallest quota whose line holds the command, and one byte of line less.
    let exact = (needed..)
        .find(|quota| quota - quota.div_euclid(5) == needed)
        .ok_or("no quota has that line")?;
    for (quota, fits) in [(exact, true), (exact - 1, false)] {
        let mut runtime: TestRuntime =
            Runtime::new(narrow(65_536, quota)?, ScriptedOwner::new(), clock()?)?;
        let admitted = runtime.submit(command(holder, 1)?);
        assert_eq!(admitted.is_ok(), fits, "{quota} bytes: {admitted:?}");
    }

    let mut runtime: TestRuntime =
        Runtime::new(narrow(10, 1 << 27)?, ScriptedOwner::new(), clock()?)?;
    for index in 1..=8_u64 {
        runtime.submit(command(holder, index)?)?;
    }
    let ninth = runtime.submit(command(holder, 9)?);
    assert!(
        matches!(ninth, Err(RuntimeError::JournalFull { capacity: 8 })),
        "{ninth:?}"
    );
    Ok(())
}

/// A command that does not fit under the reserve line retires the finished run
/// holding the room and is admitted, at every quota that holds one run.
#[test]
fn sim_a_refused_admission_retires_finished_runs_before_it_answers() -> Sim {
    let holder = tenant(1);
    let (mut left, mut stayed) = (0_u32, 0_u32);
    for quota in (4_000..20_000_usize).step_by(61) {
        let mut runtime: TestRuntime =
            Runtime::new(narrow(65_536, quota)?, succeeding(1..=1), clock()?)?;
        // A quota too small for one whole run proves nothing here.
        let Ok(report) = one(&mut runtime, command(holder, 1)?) else {
            continue;
        };
        if report.receipts().len() != 1 {
            continue;
        }
        let next = runtime.submit(command(holder, 2)?);
        assert!(next.is_ok(), "{quota} bytes: {next:?}");
        if holds(&runtime, 1) {
            stayed += 1;
        } else {
            left += 1;
        }
    }
    assert!(left > 0 && stayed > 0, "{left} retired, {stayed} stayed");
    Ok(())
}

/// A journal file is held to the same quota: past it a command is refused typed
/// and the file does not grow, a run with no room to start waits without failing
/// the tick, a cancellation passes it, and a larger quota finishes the rest after
/// a restart, each run once.
#[test]
fn sim_a_journal_file_at_its_byte_quota_refuses_and_holds_its_size() -> Sim {
    for seed in 0..4_u64 {
        let guard = TempDir::new()?;
        let path = guard.path().join("quota.journal");
        let holder = tenant(1);
        let first = seed.saturating_mul(1_000).saturating_add(1);
        // One tenant, so the pending set holds more than the quota does.
        let held_to = |bytes: usize| -> Sim<RuntimeSettings> {
            let mut one_tenant = holding(1_024)?;
            one_tenant.journal_bytes = bytes;
            Ok(one_tenant)
        };
        let journal = Journal::open(&path, 65_536, &JOURNAL_KEY)?;
        let mut runtime: TestRuntime = restore(
            held_to(32_768)?,
            succeeding(first..first + 500),
            clock()?,
            journal,
        )?;
        let mut next = first;
        let refusal = loop {
            match runtime.submit(command(holder, next)?) {
                Ok(_) => next = next.saturating_add(1),
                Err(error) => break error,
            }
        };
        assert!(
            matches!(refusal, RuntimeError::JournalBytesFull { .. }),
            "seed {seed}: {refusal:?}"
        );
        let size = std::fs::metadata(&path)?.len();
        for _ in 0..8 {
            let again = runtime.submit(command(holder, next)?);
            assert!(again.is_err(), "seed {seed}: {again:?}");
        }
        assert_eq!(std::fs::metadata(&path)?.len(), size, "seed {seed}");

        let waiting = runtime.tick()?;
        let started = u64::try_from(runtime.owner().dispatched().len())?;
        assert!(
            started > 0 && first + started < next,
            "seed {seed}: {started}"
        );
        assert!(
            waiting
                .refused()
                .iter()
                .any(|refusal| matches!(refusal.1, RuntimeError::JournalBytesFull { .. })),
            "seed {seed}: {waiting:?}"
        );
        // The last run is waiting for room; its cancellation is not.
        let last = next - 1;
        let body = proposal(
            run_of(last),
            holder,
            operation_of(last),
            &[Scope::FileRead],
            1,
            ReconciliationStrategy::Queryable,
        );
        let stop = command_of(next.saturating_add(10_000));
        runtime.submit(support::cancel(stop, &body)?)?;
        let stopped = runtime.tick()?;
        assert!(
            stopped.admitted().contains(&stop),
            "seed {seed}: {stopped:?}"
        );
        // That tick began with the finished runs leaving: the file was rewritten
        // without them and waiting runs took their room (larry#792).
        let resumed = u64::try_from(runtime.owner().dispatched().len())?;
        assert!(
            resumed > started && first + resumed < next,
            "seed {seed}: {started} then {resumed}"
        );
        let size = std::fs::metadata(&path)?.len();
        assert!(size <= 4 * 32_768, "seed {seed}: {size} bytes");
        drop(runtime);

        let journal = Journal::open(&path, 65_536, &JOURNAL_KEY)?;
        let started = resumed;
        let rest = first + started..last;
        let reached: Vec<OperationId> = rest.map(operation_of).collect();
        let mut wider: TestRuntime = restore(
            held_to(1 << 20)?,
            succeeding(first + started..last),
            clock()?,
            journal,
        )?;
        wider.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        for _ in &reached {
            wider.tick()?;
        }
        for index in first..last {
            assert_eq!(
                wider.status(holder, run_of(index))?,
                Some(RunState::Completed),
                "seed {seed}: run {index}"
            );
        }
        assert_eq!(wider.owner().dispatched(), reached, "seed {seed}");
    }
    Ok(())
}

/// What the retirements since the last take touched, the most of any one.
#[derive(Debug, Clone, Copy, Default)]
struct Touched {
    /// How many folded the journal again.
    retirements: u32,
    /// Facts folded.
    folded: usize,
    /// Run views kept.
    kept: usize,
    /// Run views let go.
    left: usize,
}

thread_local! {
    /// Whether the next fold of a whole history fails, as a process that dies
    /// between dropping retired entries and rebuilding its view would.
    static INTERRUPT: Cell<bool> = const { Cell::new(false) };
    /// What [`Probed`] counted on this thread.
    static TOUCHED: Cell<Touched> = Cell::default();
}

/// The fold, counted into [`TOUCHED`] and interrupted when [`INTERRUPT`] says so.
/// A runtime that restores nothing folds a whole journal only to retire.
#[derive(Debug, Default)]
struct Probed(FoldProjection);

impl ProjectionBackend for Probed {
    fn with_capacity(capacity: usize) -> Self {
        Self(FoldProjection::new(capacity))
    }

    fn rebuild(&mut self, journal: &Journal) -> Result<(), RuntimeError> {
        if INTERRUPT.with(|cell| cell.replace(false)) {
            return Err(RuntimeError::FoldDivergence {
                run: run_of(0),
                recorded: RunState::Reconciling,
                rederived: RunState::Draft,
            });
        }
        let held = self.0.run_count();
        self.0.rebuild(journal)?;
        let kept = self.0.run_count();
        TOUCHED.with(|cell| {
            let seen = cell.get();
            cell.set(Touched {
                retirements: seen.retirements.saturating_add(1),
                folded: seen.folded.max(journal.len()),
                kept: seen.kept.max(kept),
                left: seen.left.max(held.saturating_sub(kept)),
            });
        });
        Ok(())
    }

    fn admit(&self, event: &Event) -> Result<(), RuntimeError> {
        self.0.admit(event)
    }

    fn apply(&mut self, event: &Event) -> Result<(), RuntimeError> {
        self.0.apply(event)
    }

    fn run_state(&self, run: RunId) -> Option<RunState> {
        self.0.run_state(run)
    }

    fn run_tenant(&self, run: RunId) -> Option<TenantId> {
        self.0.run_tenant(run)
    }

    fn run_count(&self) -> usize {
        self.0.run_count()
    }

    fn effect_phase(&self, operation: OperationId) -> Option<EffectPhase> {
        self.0.effect_phase(operation)
    }

    fn effect_run(&self, operation: OperationId) -> Option<RunId> {
        self.0.effect_run(operation)
    }

    fn dispatches(&self, operation: OperationId) -> u8 {
        self.0.dispatches(operation)
    }

    fn effect_count(&self, run: RunId) -> usize {
        self.0.effect_count(run)
    }

    fn receipts(&self) -> &[TerminalReceipt] {
        self.0.receipts()
    }

    fn has_receipt(&self, operation: OperationId) -> bool {
        self.0.has_receipt(operation)
    }

    fn has_run_receipt(&self, run: RunId) -> bool {
        self.0.has_run_receipt(run)
    }

    fn authorizations(&self) -> &[ReplayRecord] {
        self.0.authorizations()
    }

    fn reserved_by_tenant(&self) -> BTreeMap<TenantId, u64> {
        self.0.reserved_by_tenant()
    }

    fn intents(&self) -> &[EffectIntent] {
        self.0.intents()
    }

    fn presented(&self, operation: OperationId) -> Option<(&Grant, WorkerId, &EffectRequest)> {
        self.0.presented(operation)
    }

    fn run_ids(&self) -> Vec<RunId> {
        self.0.run_ids()
    }
}

/// A compaction under byte pressure that dies half way loses no answer: the
/// restore over what is left reports every finished run, refuses their replays,
/// gives no budget back and runs nothing twice.
#[test]
fn sim_a_compaction_interrupted_half_way_restores_every_sealed_answer() -> Sim {
    for seed in 0..8_u64 {
        let holder = tenant(1);
        let first = seed.saturating_mul(1_000).saturating_add(1);
        let mut runtime: Runtime<Probed, ScriptedOwner> = Runtime::new(
            narrow(65_536, 16_384)?,
            succeeding(first..first + 500),
            clock()?,
        )?;
        INTERRUPT.with(|cell| cell.set(true));
        let mut next = first;
        let died = loop {
            if let Err(error) = runtime.submit(command(holder, next)?) {
                break error;
            }
            next = next.saturating_add(1);
            if let Err(error) = runtime.tick() {
                break error;
            }
        };
        assert!(
            matches!(died, RuntimeError::FoldDivergence { .. }),
            "seed {seed}: {died:?}"
        );
        let finished = first + u64::try_from(runtime.owner().dispatched().len())?;
        assert!(finished > first + 1, "seed {seed}");
        let left = runtime.remaining_budget(holder);

        let mut restored: TestRuntime = restore(
            narrow(65_536, 16_384)?,
            succeeding(finished..first + 500),
            clock()?,
            runtime.into_journal(),
        )?;
        assert_eq!(restored.remaining_budget(holder), left, "seed {seed}");
        for index in first..finished {
            assert_eq!(
                restored.status(holder, run_of(index))?,
                Some(RunState::Completed),
                "seed {seed}: run {index}"
            );
        }
        let replay = restored.submit(command(holder, first)?);
        assert!(
            matches!(replay, Err(RuntimeError::RunRetired { .. })),
            "seed {seed}: {replay:?}"
        );
        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        restored.tick()?;
        let again: Vec<OperationId> = (finished..next).map(operation_of).collect();
        assert_eq!(restored.owner().dispatched(), again, "seed {seed}");
    }
    Ok(())
}
