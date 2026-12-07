//! Seeded simulations of the one model budget a state directory's doors share
//! (larry#672). Each door is its own `Settings`, so its own connection to the
//! store, the way two processes are. Source: CWE-362 (two spenders read one
//! balance), CWE-770 (a bound holds for every path) and the kill -9 contract
//! (larry#75): a hold nobody settles stays counted.

use std::io::Write as _;
use std::path::Path;
use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::seeded::Seeded;

use crate::executor::Settings;
use crate::executor::sim_tree::scratch;
use crate::model::ModelError;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The token budget of the two-door simulation.
const BUDGET: u64 = 900;
/// What each of its calls reserves and then spends.
const RESERVE: u64 = 10;

/// One door over `state`: its own settings and so its own store connection.
/// The start names the key file beside its own tree (larry#913).
fn door(state: &Path) -> TestResult<Settings> {
    let state = state
        .to_str()
        .ok_or("the state directory is not text")?
        .to_owned();
    let key = crate::executor::sim_tree::key_file(Path::new(&state))?
        .display()
        .to_string();
    Ok(Settings::from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        _ => None,
    })?)
}

/// A call of [`RESERVE`] tokens against a `limit` token budget at `door`.
fn call(door: &Settings, tenant: &str, limit: u64) -> Result<(), ModelError> {
    door.limiter
        .before(tenant, "env", limit, u64::MAX, RESERVE, 0)
}

/// Settles a call that held `held` tokens and spent `tokens`.
fn settle(door: &Settings, tenant: &str, held: u64, tokens: u64) -> Result<(), ModelError> {
    door.limiter.record(tenant, "env", held, 0, tokens, 0)
}

/// Whether `door` refuses a call because `tokens` of `limit` are spent.
fn spent_out(door: &Settings, tenant: &str, tokens: u64, limit: u64) -> bool {
    matches!(
        call(door, tenant, limit),
        Err(ModelError::BudgetExceeded { tokens: spent, limit: bound })
            if spent == tokens && bound == limit
    )
}

/// Two doors, 100 callers at once, each at the door its seed draws: the shared
/// budget admits exactly its share, whatever the schedule, and both doors then
/// read it spent (larry#672).
#[test]
fn sim_two_doors_spending_at_once_never_pass_the_budget() -> TestResult {
    const CALLERS: usize = 100;
    const ADMITTED: usize = 90;
    for seed in 0..8_u64 {
        let state = scratch("sim-budget-doors")?;
        let doors = (door(&state)?, door(&state)?);
        let mut draw = Seeded::from_seed(seed);
        let mut chosen = Vec::with_capacity(CALLERS);
        for _ in 0..CALLERS {
            chosen.push(draw.below(2)? == 0);
        }
        let entered = Barrier::new(CALLERS);
        let held = Barrier::new(CALLERS);
        let admitted = AtomicUsize::new(0);
        let faults = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for first in chosen {
                let at = if first { &doors.0 } else { &doors.1 };
                let (entered, held, admitted, faults) = (&entered, &held, &admitted, &faults);
                scope.spawn(move || {
                    entered.wait();
                    let answer = call(at, "tenant", BUDGET);
                    held.wait();
                    match answer {
                        Ok(()) => {
                            admitted.fetch_add(1, Ordering::Relaxed);
                            if settle(at, "tenant", RESERVE, RESERVE).is_err() {
                                faults.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Err(ModelError::BudgetExceeded { .. }) => {}
                        Err(_) => {
                            faults.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert_eq!(faults.load(Ordering::Relaxed), 0, "seed {seed}");
        assert_eq!(admitted.load(Ordering::Relaxed), ADMITTED, "seed {seed}");
        assert!(spent_out(&doors.0, "tenant", BUDGET, BUDGET), "{seed}");
        assert!(spent_out(&doors.1, "tenant", BUDGET, BUDGET), "{seed}");
        assert!(call(&doors.1, "other", BUDGET).is_ok(), "{seed}");
    }
    Ok(())
}

/// A door that dies holding a call leaves the hold counted, in tokens and in
/// money, and a settled call is read at every other door (larry#672).
#[test]
fn sim_a_hold_outlives_its_door_and_a_failed_call_releases_it() -> TestResult {
    let state = scratch("sim-budget-kill")?;
    let killed = door(&state)?;
    killed
        .limiter
        .before("tenant", "env", BUDGET, BUDGET, BUDGET, BUDGET)?;
    drop(killed);
    let next = door(&state)?;
    assert!(spent_out(&next, "tenant", 0, BUDGET), "tokens are held");
    let money = next
        .limiter
        .before("tenant", "env", u64::MAX, BUDGET, RESERVE, 0);
    assert!(
        matches!(
            money,
            Err(ModelError::MoneyBudgetExceeded {
                micros: 0,
                limit: BUDGET
            })
        ),
        "money is held: {money:?}"
    );
    // A failed call releases its hold and spends nothing.
    next.limiter.record("tenant", "env", BUDGET, BUDGET, 0, 0)?;
    let third = door(&state)?;
    next.limiter
        .before("tenant", "env", BUDGET, BUDGET, RESERVE, RESERVE)?;
    third
        .limiter
        .record("tenant", "env", RESERVE, RESERVE, 7, 3)?;
    assert!(spent_out(&next, "tenant", 7, 7), "tokens settled elsewhere");
    let money = next.limiter.before("tenant", "env", u64::MAX, 3, 1, 0);
    assert!(
        matches!(
            money,
            Err(ModelError::MoneyBudgetExceeded {
                micros: 3,
                limit: 3
            })
        ),
        "money settled elsewhere: {money:?}"
    );
    // Neither hold is left: one token and one micro-dollar past what is spent
    // admits the next call.
    next.limiter.before("tenant", "env", 8, 4, 1, 1)?;
    Ok(())
}

/// One tenant opens 256 routes and no more, another tenant is untouched, a
/// refused call writes no row, and a usage past the signed range is counted
/// whole (CWE-770, CWE-190).
#[test]
fn sim_the_stored_budget_is_bounded_per_tenant_and_counts_whole() -> TestResult {
    let state = scratch("sim-budget-bound")?;
    let at = door(&state)?;
    assert!(spent_out(&at, "tenant", 0, 0), "a zero budget admits none");
    for index in 0..256_u32 {
        at.limiter
            .record("tenant", &format!("route-{index}"), 0, 0, 1, 0)?;
    }
    let past = at
        .limiter
        .before("tenant", "one-more", u64::MAX, u64::MAX, 1, 0);
    assert!(
        matches!(past, Err(ModelError::LimiterFull { limit: 256 })),
        "the 257th route is refused, so the refused call above held no row: {past:?}"
    );
    at.limiter
        .before("tenant", "route-0", u64::MAX, u64::MAX, 1, 0)?;
    call(&at, "other", BUDGET)?;
    settle(&at, "other", RESERVE, u64::MAX)?;
    assert!(spent_out(&door(&state)?, "other", u64::MAX, BUDGET));
    Ok(())
}

/// A row that no longer holds a number refuses the call: a damaged budget is
/// never read as an unspent one (CWE-636).
#[test]
fn sim_a_damaged_budget_row_admits_nothing() -> TestResult {
    let state = scratch("sim-budget-damaged")?;
    let at = door(&state)?;
    settle(&at, "tenant", 0, 1)?;
    let store = Connection::open(state.join("executor.db"))?;
    store.execute("UPDATE model_budgets SET spent_tokens = 'lost'", [])?;
    let refused = call(&at, "tenant", BUDGET);
    assert!(
        matches!(refused, Err(ModelError::BudgetUnavailable { .. })),
        "{refused:?}"
    );
    store.execute("DROP TABLE model_budgets", [])?;
    let gone = call(&at, "tenant", BUDGET);
    assert!(
        matches!(gone, Err(ModelError::BudgetUnavailable { .. })),
        "{gone:?}"
    );
    Ok(())
}

/// The cost of the stored budget on the call path (SD-5): 512 holds and settles,
/// every one counted, with their percentiles written out.
#[test]
fn a_stored_hold_and_settle_counts_every_call_and_reports_its_cost() -> TestResult {
    const CALLS: u64 = 512;
    let state = scratch("sim-budget-cost")?;
    let at = door(&state)?;
    let mut micros = Vec::new();
    for _ in 0..CALLS {
        let started = Instant::now();
        call(&at, "tenant", u64::MAX)?;
        settle(&at, "tenant", RESERVE, RESERVE)?;
        micros.push(started.elapsed().as_micros());
    }
    micros.sort_unstable();
    let mut out = std::io::stdout().lock();
    for percent in [50_usize, 95, 99] {
        let rank = micros.len().saturating_mul(percent).div_ceil(100);
        let sample = micros
            .get(rank.saturating_sub(1))
            .ok_or("a sample per percentile")?;
        writeln!(out, "stored hold and settle p{percent}: {sample} us")?;
    }
    let total = CALLS.saturating_mul(RESERVE);
    assert!(spent_out(&door(&state)?, "tenant", total, total));
    Ok(())
}
