//! Seeded simulations of the code mode sandbox when a bound is passed in the middle of a batch of
//! tool calls (larry#1045, part of larry#828), judged by what the person's files see: the tools.
//!
//! Requirement proved: once a call has answered past a bound, or the clock the run reads has
//! passed the wall, no later call of the same write reaches a tool, whichever way the clock
//! moves: a tool that moves it, a read that hops three hours, a read that steps backwards. A
//! refusal counts as a call that answered. A batch that stays inside every bound is answered whole
//! and in order. One seed and one clock give one trace. Sources: CWE-400 (uncontrolled resource
//! consumption), CWE-367 (a check that lags the act it guards), CWE-682 (a clock read as if it
//! only moved forwards).

#[path = "support/json_at.rs"]
mod json_at;

use std::cell::Cell;
use std::error::Error;
use std::fmt::Write as _;
use std::time::Duration;

use json_at::At as _;
use lgwks_larry::executor::code::{
    Bound, Bounds, CodeEnd, CodeRun, CodeTools, ToolRefused, run_code,
};
use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The wall bound every run here is under.
const WALL: Duration = Duration::from_secs(5);

/// Three hours: the hop a phone's clock makes between two towers.
const HOP: Duration = Duration::from_secs(3 * 60 * 60);

/// Bounds under which a batch of up to 12 calls fits, and only the wall or the input binds.
fn bounds() -> Bounds {
    let mut bounds = Bounds::default();
    bounds.fuel = 400_000_000;
    bounds.calls = 12;
    bounds.output = 16 * 1024;
    bounds.wall = WALL;
    bounds
}

/// A program that writes `count` call frames in one write, then returns 1 without reading an
/// answer: the whole batch waits at the host at once.
fn batch(count: u64) -> Result<String, std::fmt::Error> {
    let mut program = String::from("std.out.puts('");
    for turn in 0..count {
        write!(program, "[\"call\",\"edit\",{{\"i\":{turn}}}]\\n")?;
    }
    program.push_str("'); std.out.flush(); return 1");
    Ok(program)
}

/// What one call does when it reaches the tools.
#[derive(Debug, Clone, Copy)]
struct Step {
    /// Whether the tool refuses.
    refuse: bool,
    /// Where the call leaves the clock, when it moves it.
    clock_to: Option<Duration>,
}

impl Step {
    /// A call that answers and leaves the clock alone.
    const PLAIN: Step = Step {
        refuse: false,
        clock_to: None,
    };
}

/// Tools that follow a plan by the order calls reach them and record every call.
struct Script<'cell> {
    /// The `i` each call that reached the tools carried, in order.
    entered: Vec<u64>,
    /// What the nth call does; a call past the plan is a plain one.
    plan: Vec<Step>,
    /// The clock the run reads.
    clock: &'cell Cell<Duration>,
    /// Set once a clock read has returned the wall or more.
    late: &'cell Cell<bool>,
    /// Calls that reached the tools after a read had passed the wall.
    after_late: u64,
}

impl<'cell> Script<'cell> {
    /// Tools over `plan` and the cells the clock seam shares.
    fn new(plan: Vec<Step>, clock: &'cell Cell<Duration>, late: &'cell Cell<bool>) -> Self {
        Script {
            entered: Vec::new(),
            plan,
            clock,
            late,
            after_late: 0,
        }
    }
}

impl CodeTools for Script<'_> {
    fn call(&mut self, _name: &str, arguments: &Value) -> Result<Value, ToolRefused> {
        if self.late.get() {
            self.after_late = self.after_late.saturating_add(1);
        }
        let nth = self.entered.len();
        let Some(carried) = arguments.get("i").and_then(Value::as_u64) else {
            return Err(ToolRefused::new("malformed", "a call with no number"));
        };
        self.entered.push(carried);
        let step = match self.plan.get(nth) {
            Some(step) => *step,
            None => Step::PLAIN,
        };
        if let Some(to) = step.clock_to {
            self.clock.set(to);
        }
        match step.refuse {
            true => Err(ToolRefused::new("denied", "the gate refused this call")),
            false => Ok(json!(1)),
        }
    }
}

/// Whether the tools refused each call the report lists, in order.
fn refusals(run: &CodeRun) -> Result<Vec<bool>, Box<dyn Error>> {
    let report = run.to_json();
    let calls = report
        .at("/calls")?
        .as_array()
        .ok_or_else(|| format!("no call list: {report}"))?;
    calls
        .iter()
        .map(|call| {
            call.at("/refused")?
                .as_bool()
                .ok_or_else(|| format!("no refusal flag: {report}").into())
        })
        .collect()
}

/// The `end` member of the run's report.
fn end_of(run: &CodeRun) -> Result<Value, Box<dyn Error>> {
    Ok(run.to_json().at("/end")?.clone())
}

/// The `trace` member of the run's report.
fn trace_of(run: &CodeRun) -> Result<Value, Box<dyn Error>> {
    Ok(run.to_json().at("/trace")?.clone())
}

/// A run of `program` on the clock `clock`, which tools may move.
fn run_on(
    program: &str,
    seed: u64,
    bounds: &Bounds,
    clock: &Cell<Duration>,
    tools: &mut Script<'_>,
) -> Result<CodeRun, Box<dyn Error>> {
    Ok(run_code(program, seed, bounds, &mut || clock.get(), tools)?)
}

/// A tool answers with a refusal and, in the same breath, leaves the clock at the wall: the calls
/// queued behind it must not reach a tool, and the report names the wall and lists exactly the
/// calls that ran, the refused one flagged. One nanosecond short of the wall the same batch is
/// answered whole.
#[test]
fn sim_code_sandbox_late_a_refusal_that_passes_the_wall_ends_the_batch() -> TestResult {
    // Story: a gate says no to the third of five queued edits as the laptop lid is shut for a week.
    let program = batch(5)?;
    let plan = |to: Duration| {
        vec![
            Step::PLAIN,
            Step::PLAIN,
            Step {
                refuse: true,
                clock_to: Some(to),
            },
        ]
    };

    let clock = Cell::new(Duration::ZERO);
    let late = Cell::new(false);
    let mut tools = Script::new(plan(HOP), &clock, &late);
    let run = run_on(&program, 7, &bounds(), &clock, &mut tools)?;
    assert_eq!(*run.end(), CodeEnd::Bound(Bound::Wall), "{run:?}");
    assert_eq!(
        tools.entered,
        [0, 1, 2],
        "calls past the wall reached a tool"
    );
    assert_eq!(refusals(&run)?, [false, false, true], "{run:?}");
    assert_eq!(
        end_of(&run)?,
        json!({"event": "code_bound", "bound": "wall", "limit": "5000"}),
        "the stop names the wall in milliseconds"
    );
    let again_clock = Cell::new(Duration::ZERO);
    let mut again_tools = Script::new(plan(HOP), &again_clock, &late);
    let again = run_on(&program, 7, &bounds(), &again_clock, &mut again_tools)?;
    assert_eq!(
        trace_of(&again)?,
        trace_of(&run)?,
        "one seed and one clock give one trace"
    );

    let near = Cell::new(Duration::ZERO);
    let short = WALL.saturating_sub(Duration::from_nanos(1));
    let mut inside = Script::new(plan(short), &near, &late);
    let whole = run_on(&program, 7, &bounds(), &near, &mut inside)?;
    assert_eq!(
        *whole.end(),
        CodeEnd::Returned(json!(1)),
        "a nanosecond short of the wall is inside it: {whole:?}"
    );
    assert_eq!(
        inside.entered,
        [0, 1, 2, 3, 4],
        "the batch is answered whole and in order"
    );
    assert_eq!(
        refusals(&whole)?,
        [false, false, true, false, false],
        "{whole:?}"
    );
    assert_ne!(
        trace_of(&whole)?,
        trace_of(&run)?,
        "a run stopped at the wall and one that finished are not one trace"
    );
    Ok(())
}

/// How the clock the run reads behaves across its reads.
#[derive(Debug, Clone, Copy)]
enum Weather {
    /// Read `at` reads three hours on, and every read after it too.
    Hop,
    /// Read `at` reads three hours on, and the next read has stepped back to zero.
    HopAndBack,
    /// The run starts at 100 s and every read after it steps back to zero, wall 1 s.
    StepsBack,
}

/// Runs a batch of `size` calls under `weather` striking at read `at`, and judges the run by the
/// tools: no call reached them after a read passed the wall; a run no read passed the wall in was
/// answered whole.
fn weathered(seed: u64, size: u64, at: u32, weather: Weather) -> TestResult {
    let reads = Cell::new(0_u32);
    let late = Cell::new(false);
    let clock = Cell::new(Duration::ZERO);
    let mut bounds = bounds();
    if let Weather::StepsBack = weather {
        bounds.wall = Duration::from_secs(1);
    }
    let wall = bounds.wall;
    let mut seam = || {
        let read = reads.get().saturating_add(1);
        reads.set(read);
        let strike = at.max(2);
        let now = match weather {
            Weather::Hop if read >= strike => HOP,
            Weather::HopAndBack if read == strike => HOP,
            Weather::StepsBack if read == 1 => Duration::from_secs(100),
            Weather::Hop | Weather::HopAndBack | Weather::StepsBack => Duration::ZERO,
        };
        if now >= wall && read > 1 {
            late.set(true);
        }
        now
    };
    let mut tools = Script::new(Vec::new(), &clock, &late);
    let run = run_code(&batch(size)?, seed, &bounds, &mut seam, &mut tools)?;
    let story = format!("seed {seed} batch {size} read {at} {weather:?}: {run:?}");
    assert_eq!(
        tools.after_late, 0,
        "a call reached a tool after the wall: {story}"
    );
    let order: Vec<u64> = (0..u64::try_from(tools.entered.len())?).collect();
    assert_eq!(
        tools.entered, order,
        "calls ran out of order or twice: {story}"
    );
    assert!(
        usize::try_from(reads.get())? > tools.entered.len(),
        "the clock is read at the start and after each call, and was read {} times for {} calls: {story}",
        reads.get(),
        tools.entered.len()
    );
    match late.get() {
        true => {
            assert_eq!(*run.end(), CodeEnd::Bound(Bound::Wall), "{story}");
            // Every call before the late read was preceded by a read of its own.
            assert!(
                tools.entered.len() < usize::try_from(at.max(2))?,
                "{} calls answered before read {}, which passed the wall: {story}",
                tools.entered.len(),
                at.max(2)
            );
        }
        false => {
            assert_eq!(*run.end(), CodeEnd::Returned(json!(1)), "{story}");
            assert_eq!(u64::try_from(tools.entered.len())?, size, "{story}");
            assert_eq!(refusals(&run)?.len(), tools.entered.len(), "{story}");
        }
    }
    Ok(())
}

/// The clock the run reads hops three hours (or steps back) at a seeded read: whichever read it
/// strikes, the tools see no call once a read has passed the wall, and a clock that only steps
/// backwards never ends a run.
#[test]
fn sim_code_sandbox_late_a_clock_that_hops_or_steps_back_never_lets_a_call_through_late()
-> TestResult {
    // Story: a phone is approved on a plane; the clock hops towers three hours and NTP steps it back.
    let mut draw = Seeded::from_seed(0x1045_0001);
    for round in 0..36_u64 {
        let size = draw.below(12)?.saturating_add(1);
        let at = u32::try_from(draw.below(size.saturating_add(3))?)?.saturating_add(2);
        let weather = match round % 3 {
            0 => Weather::Hop,
            1 => Weather::HopAndBack,
            _ => Weather::StepsBack,
        };
        weathered(round, size, at, weather)?;
    }
    Ok(())
}

/// A script whose call number `at` answers `bytes` of text.
struct BigAnswer<'cell> {
    /// The plan and the record.
    script: Script<'cell>,
    /// The call that answers big.
    at: u64,
    /// How big.
    bytes: usize,
}

impl CodeTools for BigAnswer<'_> {
    fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ToolRefused> {
        let big = arguments.get("i").and_then(Value::as_u64) == Some(self.at);
        let answer = self.script.call(name, arguments)?;
        match big {
            true => Ok(Value::from("x".repeat(self.bytes))),
            false => Ok(answer),
        }
    }
}

/// A call number `at` answers past the input bound and moves the clock to the wall at once, in a
/// batch whose other calls alternate between refused and answered: whichever bound the run names,
/// the calls behind it never reach a tool and the report lists exactly the ones that did.
#[test]
fn sim_code_sandbox_late_two_bounds_in_one_call_still_stop_the_batch() -> TestResult {
    // Story: one tool answer is huge and slow at once; the agent had queued eleven edits behind it.
    let mut draw = Seeded::from_seed(0x1045_0002);
    for round in 0..12_u64 {
        let size = draw.below(11)?.saturating_add(2);
        let at = draw.below(size)?;
        let bounds = bounds();
        let flood = bounds
            .program
            .saturating_mul(6)
            .saturating_add(bounds.output);
        let clock = Cell::new(Duration::ZERO);
        let late = Cell::new(false);
        let plan: Vec<Step> = (0..size)
            .map(|turn| Step {
                refuse: turn % 2 == 1 && turn != at,
                clock_to: (turn == at).then_some(WALL),
            })
            .collect();
        let mut tools = BigAnswer {
            script: Script::new(plan, &clock, &late),
            at,
            bytes: flood,
        };
        let run = run_code(
            &batch(size)?,
            round,
            &bounds,
            &mut || clock.get(),
            &mut tools,
        )?;
        let story = format!("round {round}: call {at} of {size}: {run:?}");
        assert!(
            matches!(*run.end(), CodeEnd::Bound(Bound::Output | Bound::Wall)),
            "{story}"
        );
        let want: Vec<u64> = (0..=at).collect();
        assert_eq!(tools.script.entered, want, "{story}");
        let owed: Vec<bool> = (0..=at).map(|turn| turn % 2 == 1 && turn != at).collect();
        assert_eq!(refusals(&run)?, owed, "{story}");
    }
    Ok(())
}

/// The calls bound is a bound on what reaches the tools: a batch of exactly the bound is answered
/// whole, one more is stopped at the calls bound, and no tool sees more calls than the bound.
#[test]
fn sim_code_sandbox_late_no_batch_reaches_the_tools_more_than_the_calls_bound() -> TestResult {
    // Story: an agent invents a loop of forty edits and writes them all in one go.
    let mut draw = Seeded::from_seed(0x1045_0003);
    for round in 0..8_u64 {
        let mut limited = bounds();
        let allowed = draw.below(6)?.saturating_add(1);
        limited.calls = usize::try_from(allowed)?;
        let clock = Cell::new(Duration::ZERO);
        let late = Cell::new(false);

        let mut inside = Script::new(Vec::new(), &clock, &late);
        let whole = run_on(&batch(allowed)?, round, &limited, &clock, &mut inside)?;
        assert_eq!(
            *whole.end(),
            CodeEnd::Returned(json!(1)),
            "round {round}: {allowed} calls under a bound of {allowed}: {whole:?}"
        );
        assert_eq!(
            inside.entered.len(),
            usize::try_from(allowed)?,
            "round {round}"
        );

        let over = allowed.saturating_add(draw.below(30)?.saturating_add(1));
        let mut past = Script::new(Vec::new(), &clock, &late);
        let stopped = run_on(&batch(over)?, round, &limited, &clock, &mut past)?;
        assert_eq!(
            *stopped.end(),
            CodeEnd::Bound(Bound::Calls),
            "round {round}: {over} calls under a bound of {allowed}: {stopped:?}"
        );
        assert!(
            past.entered.len() <= limited.calls,
            "round {round}: {} calls reached the tools under a bound of {allowed}",
            past.entered.len()
        );
        assert_eq!(
            refusals(&stopped)?.len(),
            past.entered.len(),
            "round {round}: the report lists what ran"
        );
    }
    Ok(())
}

/// A wall of nothing: the first read already is the wall. The program is stopped at the wall and
/// no more than the one call that was already waiting reaches a tool.
#[test]
fn sim_code_sandbox_late_a_wall_of_nothing_lets_at_most_one_call_through() -> TestResult {
    // Story: a child on the keyboard sets the wall to zero and an agent queues six edits.
    let mut zero = bounds();
    zero.wall = Duration::ZERO;
    let clock = Cell::new(Duration::ZERO);
    let late = Cell::new(false);
    let mut tools = Script::new(Vec::new(), &clock, &late);
    let run = run_on(&batch(6)?, 3, &zero, &clock, &mut tools)?;
    assert_eq!(*run.end(), CodeEnd::Bound(Bound::Wall), "{run:?}");
    assert!(
        tools.entered.len() <= 1,
        "{} calls reached the tools past a wall of nothing: {run:?}",
        tools.entered.len()
    );
    assert_eq!(refusals(&run)?.len(), tools.entered.len(), "{run:?}");
    Ok(())
}
