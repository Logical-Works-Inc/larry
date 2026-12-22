//! A runtime killed, restarted on a clock that went backwards, double-clicked and revoked at
//! random never repeats an effect it may not (E71, E28, larry#75, larry#182, larry#197).
//!
//! Source: the write-ahead rule (the intent is durable before the owner is reached), at-most-once
//! effects for a strategy that cannot be queried or repeated, and the retry rule RQ-009 of
//! `lgwks_runtime` (a resend needs the owner's deduplication contract and the attempt budget).
//! Requirement proved: across every incarnation of a seeded program of offers, duplicate offers,
//! ticks, withdrawals, kills with a torn tail and restarts on a clock that may stand earlier than
//! before, an operation whose strategy cannot be repeated reaches its owner at most once, a
//! repeatable one at most the attempt budget, a withdrawn one never again after the withdrawal,
//! and the file always opens.

use crate::sim_kit;
use crate::support;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::binding::{BindingError, ResolvedEffect};
use lgwks_larry::contracts::effect::{
    EffectIntent, EffectOutcome, MAX_EFFECT_ATTEMPTS, ReconciliationStrategy,
};
use lgwks_larry::runtime::journal::Journal;
use lgwks_larry::runtime::owner::EffectOwner;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::{FoldProjection, ProjectionBackend};
use lgwks_larry::runtime::{Runtime, restore};
use lgwks_runtime::kernel::cap::{Auth, Cap};
use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::seeded::Seeded;

use sim_kit::{JOURNAL_KEY, Sim, fresh_journal, read_work};
use support::{Client, command_id, epoch, operation, settings, submit};

/// The operations a program names.
const OPERATIONS: u8 = 6;

/// An owner that answers every reach from its own seeded draw, and says whether it deduplicates.
/// The scripted double keeps the record of what was reached; its own answer is redrawn.
struct Chaos {
    /// The scripted double beneath, with nothing scripted.
    inner: ScriptedOwner,
    /// The draws of this incarnation.
    rng: Seeded,
    /// Whether the endpoint declares a deduplication window.
    dedups: bool,
}

impl Chaos {
    /// The answer drawn in place of `asked`: success or an ambiguous outcome for its operation.
    fn answer(&mut self, asked: &EffectOutcome) -> EffectOutcome {
        let operation = asked.operation();
        match self.rng.index(2) {
            Ok(0) => EffectOutcome::Succeeded { operation },
            Ok(_) | Err(_) => EffectOutcome::Unknown { operation },
        }
    }

    /// How many times `named` was reached by a mutating call in this incarnation.
    fn reaches(&self, named: u8) -> usize {
        self.inner
            .dispatched()
            .iter()
            .filter(|&&reach| reach == operation(named))
            .count()
    }
}

impl EffectOwner for Chaos {
    fn resolve(&mut self, intent: &EffectIntent) -> Result<Option<ResolvedEffect>, BindingError> {
        self.inner.resolve(intent)
    }

    fn dispatch(
        &mut self,
        intent: &EffectIntent,
        proof: &Auth,
        required: &[Cap],
        at: SystemTime,
    ) -> Result<EffectOutcome, BindingError> {
        let asked = self.inner.dispatch(intent, proof, required, at)?;
        Ok(self.answer(&asked))
    }

    fn reconcile(&mut self, intent: &EffectIntent, at: SystemTime) -> EffectOutcome {
        let asked = self.inner.reconcile(intent, at);
        self.answer(&asked)
    }

    fn deduplication_window(&self, _intent: &EffectIntent) -> Option<Duration> {
        self.dedups.then_some(Duration::MAX)
    }
}

/// A runtime over the chaos owner.
type Chaotic = Runtime<FoldProjection, Chaos>;

/// What one seed's program has done so far.
struct Program {
    /// The file every incarnation shares.
    path: PathBuf,
    /// The strategy each operation was offered under.
    strategy: BTreeMap<u8, ReconciliationStrategy>,
    /// Mutating reaches of every ended incarnation, by operation.
    reached: BTreeMap<u8, usize>,
    /// The operations withdrawn by name, with how often they had been reached by then.
    withdrawn: BTreeMap<u8, usize>,
    /// Whether the endpoint deduplicates, for the whole program.
    dedups: bool,
    /// The seed, to name a failure.
    seed: u64,
    /// How many incarnations have started.
    lives: u64,
}

impl Program {
    /// The runtime of the next incarnation: the file replayed, its fence at the authority source,
    /// every withdrawal re-delivered, on a clock the seed places anywhere in the validity window.
    fn start(&mut self, rng: &mut Seeded) -> Sim<Chaotic> {
        self.lives = self.lives.saturating_add(1);
        let settings = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
        let source = settings.security_epoch;
        let journal = Journal::open(&self.path, settings.journal_capacity, &JOURNAL_KEY)
            .map_err(|refusal| format!("seed {}: the file is refused: {refusal:?}", self.seed))?;
        let at = epoch()?
            .duration_since(SystemTime::UNIX_EPOCH)?
            .saturating_add(Duration::from_secs(rng.below(2_400)?));
        let owner = Chaos {
            inner: ScriptedOwner::new(),
            rng: Seeded::from_seed(self.seed ^ self.lives.rotate_left(32)),
            dedups: self.dedups,
        };
        let mut runtime: Chaotic = restore(settings, owner, Clock::virtual_at(at), journal)?;
        runtime.fence_mut().authenticate(source)?;
        for &named in self.withdrawn.keys() {
            runtime.fence_mut().revoke(operation(named))?;
        }
        Ok(runtime)
    }

    /// How many times `named` reached an owner in the ended incarnations.
    fn before(&self, named: u8) -> usize {
        match self.reached.get(&named) {
            Some(&times) => times,
            None => 0,
        }
    }

    /// How many times `named` has reached the owner in all incarnations, `runtime`'s included.
    fn reaches(&self, runtime: &Chaotic, named: u8) -> usize {
        self.before(named)
            .saturating_add(runtime.owner().reaches(named))
    }

    /// The program's invariants, read after every step.
    fn check(&self, runtime: &Chaotic, step: u32) {
        for (&named, &strategy) in &self.strategy {
            let times = self.reaches(runtime, named);
            let most = match strategy {
                ReconciliationStrategy::IdempotentRetrySafe => usize::from(MAX_EFFECT_ATTEMPTS),
                ReconciliationStrategy::RequiresHuman | ReconciliationStrategy::Queryable | _ => 1,
            };
            assert!(
                times <= most,
                "seed {} step {step}: operation {named} under {strategy:?} reached its owner {times} times, at most {most}",
                self.seed
            );
            if let Some(&then) = self.withdrawn.get(&named) {
                assert_eq!(
                    times, then,
                    "seed {} step {step}: operation {named} reached its owner after it was withdrawn",
                    self.seed
                );
            }
        }
        assert!(
            runtime.projection().receipts().len() <= usize::from(OPERATIONS),
            "seed {} step {step}: more receipts than operations",
            self.seed
        );
    }

    /// Ends the incarnation `runtime`, the way a kill does, and leaves a torn tail behind when
    /// `torn` bytes of the file's own start are appended to it.
    fn kill(&mut self, runtime: Chaotic, torn: usize) -> Sim<()> {
        for named in 1..=OPERATIONS {
            let times = self.reaches(&runtime, named);
            self.reached.insert(named, times);
        }
        drop(runtime);
        if torn > 0 {
            append_torn(&self.path, torn)?;
        }
        Ok(())
    }
}

/// Appends the first `torn` bytes of the file to its end: what an append a kill interrupted leaves.
fn append_torn(path: &Path, torn: usize) -> Sim<()> {
    let whole = fs::read(path)?;
    let partial = whole.get(..torn.min(whole.len())).ok_or("a prefix")?;
    fs::OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(partial)?;
    Ok(())
}

/// One seed's program: forty steps drawn from the seed.
fn drive(seed: u64) -> Sim<(Vec<usize>, usize)> {
    let (_guard, path) = fresh_journal("chaos", seed)?;
    let mut rng = Seeded::from_seed(seed);
    let mut program = Program {
        path,
        strategy: BTreeMap::new(),
        reached: BTreeMap::new(),
        withdrawn: BTreeMap::new(),
        dedups: rng.index(2)? == 0,
        seed,
        lives: 0,
    };
    let strategies = [
        ReconciliationStrategy::RequiresHuman,
        ReconciliationStrategy::Queryable,
        ReconciliationStrategy::IdempotentRetrySafe,
    ];
    let mut runtime = program.start(&mut rng)?;
    for step in 0..40_u32 {
        let named = u8::try_from(rng.below(u64::from(OPERATIONS))?)?.saturating_add(1);
        match rng.index(8)? {
            0 | 1 => {
                // A first offer, or the same command again: a double click or an agent retry.
                let chosen = *strategies
                    .get(rng.index(strategies.len())?)
                    .ok_or("a strategy")?;
                let strategy = *program.strategy.entry(named).or_insert(chosen);
                // A typed refusal of the door is an answer; the invariants below still hold.
                let command = submit(command_id(named), &read_work(named, 1, strategy))?;
                if let Err(refusal) = Client::submit(&mut runtime, command) {
                    assert!(
                        !refusal.to_string().is_empty(),
                        "seed {seed} step {step}: a refusal says why"
                    );
                }
            }
            2..=4 => {
                // The tick may refuse a reach (a typed answer); it must never repeat one.
                for _ in 0..=rng.index(3)? {
                    if runtime.tick().is_err() {
                        break;
                    }
                }
            }
            5 => {
                let reached = program.reaches(&runtime, named);
                if runtime.fence_mut().revoke(operation(named)).is_ok() {
                    program.withdrawn.entry(named).or_insert(reached);
                }
            }
            6 => {
                // Refused only at the top of the epoch space, which a program never reaches.
                runtime.fence_mut().advance_epoch()?;
            }
            _ => {
                let torn = if rng.index(2)? == 0 {
                    0
                } else {
                    rng.index(40)?.saturating_add(1)
                };
                program.kill(runtime, torn)?;
                runtime = program.start(&mut rng)?;
            }
        }
        program.check(&runtime, step);
    }
    program.kill(runtime, 0)?;
    let reopened = Journal::open(&program.path, 4096, &JOURNAL_KEY)
        .map_err(|refusal| format!("seed {seed}: the last file is refused: {refusal:?}"))?;
    let counts = (1..=OPERATIONS)
        .map(|named| program.before(named))
        .collect();
    Ok((counts, reopened.len()))
}

/// Story: a monkey drives the runtime for forty steps: it offers work, offers it again, ticks,
/// withdraws an operation, bumps the epoch and kills the host mid-append, which restarts on a
/// clock that may have gone back. Whatever it does, no operation reaches its owner more than its
/// strategy allows, a withdrawn one never reaches it again, and the same seed does the same.
#[test]
fn sim_a_monkey_with_kills_and_a_stepped_back_clock_never_repeats_an_effect() -> Sim<()> {
    let (mut reached, mut repeated, mut longest) = (0_usize, 0_usize, 0_usize);
    for seed in 0_u64..96 {
        let first = drive(seed)?;
        let second = drive(seed)?;
        assert_eq!(first, second, "seed {seed}: one seed, one world");
        reached = reached.saturating_add(first.0.iter().sum::<usize>());
        repeated = repeated.saturating_add(first.0.iter().filter(|&&times| times > 1).count());
        longest = longest.max(first.1);
    }
    // The program must have driven what it claims to bound: reaches, resends and a real journal.
    assert!(reached > 0, "no seed reached an owner");
    assert!(repeated > 0, "no repeatable effect was ever resent");
    assert!(longest > 10, "no seed wrote a journal of any length");
    Ok(())
}
