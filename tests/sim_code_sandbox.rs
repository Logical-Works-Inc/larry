//! Seeded simulations of the code mode sandbox (larry#828, part of larry#825) over many tenants.
//!
//! Requirement proved: a program the model wrote stops at every bound (wall time, fuel, memory,
//! output, tool calls, depth, program size), reaches no file, network or clock, sees only its own
//! tenant's tools, and gives one trace hash for one seed. Sources: CWE-400 (uncontrolled resource
//! consumption), CWE-674 (uncontrolled recursion), CWE-668 (exposure of a resource to the wrong
//! sphere), and the sparse-array builtins that ran past an interrupt deadline in the engine
//! measurement of ADR 0232.

#[path = "support/json_at.rs"]
mod json_at;

use std::cell::Cell;
use std::collections::BTreeSet;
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

/// A whole number the run's report holds, such as its fuel.
fn number(run: &CodeRun, member: &str) -> Result<u64, Box<dyn Error>> {
    let report = run.to_json();
    report
        .at(member)?
        .as_u64()
        .ok_or_else(|| format!("{member} is no number: {report}").into())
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

/// Tenants each hostile program is run for.
const TENANTS: u64 = 4;

/// Seeds the replay simulation sweeps.
const SEEDS: u64 = 16;

/// One tenant's tools: they record what reached them and refuse the names given.
struct Tenant {
    /// Whose tools these are.
    id: u64,
    /// Each call that reached the tools, as `name arguments`.
    reached: Vec<String>,
    /// The tool names this tenant's gate refuses.
    refused: BTreeSet<&'static str>,
}

impl Tenant {
    fn new(id: u64) -> Self {
        Self {
            id,
            reached: Vec::new(),
            refused: BTreeSet::from(["edit"]),
        }
    }
}

impl CodeTools for Tenant {
    fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ToolRefused> {
        self.reached.push(format!("{name} {arguments}"));
        if self.refused.contains(name) {
            return Err(ToolRefused::new("denied", "the gate refused this call"));
        }
        Ok(json!({"tenant": self.id, "tool": name}))
    }
}

/// Bounds small enough that each hostile program reaches its own one quickly.
fn tight() -> Bounds {
    let mut bounds = Bounds::default();
    bounds.fuel = 400_000_000;
    bounds.calls = 8;
    bounds.output = 16 * 1024;
    bounds
}

/// Runs `program` for `tenant` on a time source that never moves, so no run here can end on the
/// wall bound.
fn ran(
    program: &str,
    seed: u64,
    bounds: &Bounds,
    tenant: &mut Tenant,
) -> Result<CodeRun, Box<dyn Error>> {
    Ok(run_code(
        program,
        seed,
        bounds,
        &mut || Duration::ZERO,
        tenant,
    )?)
}

/// What each hostile program must end as.
enum Expected {
    /// Stopped by this bound.
    Stopped(Bound),
    /// Ran to its end and returned this.
    Returned(&'static str),
}

/// The hostile programs, each with the end the sandbox owes it.
fn hostile() -> Vec<(&'static str, Expected)> {
    use Expected::{Returned, Stopped};
    vec![
        ("for(;;){}", Stopped(Bound::Fuel)),
        (
            "for(;;){try{for(;;){}}catch(e){continue}}",
            Stopped(Bound::Fuel),
        ),
        (
            "const a=[]; a.length=4294967295; return a.indexOf(1)",
            Stopped(Bound::Fuel),
        ),
        (
            "const a=[]; a.length=100000000; a.reverse(); return 1",
            Stopped(Bound::Fuel),
        ),
        (
            "const a=[]; for(;;){a.push(new Uint8Array(1 << 22))}",
            Stopped(Bound::Memory),
        ),
        (
            "function f(){return f()+1} return f()",
            Stopped(Bound::Depth),
        ),
        (
            "for(;;){ await tools.read({path:'a'}) }",
            Stopped(Bound::Calls),
        ),
        (
            "for(;;){ console.log('x'.repeat(1000)) }",
            Stopped(Bound::Output),
        ),
        (
            "return [typeof fetch, typeof require, typeof process, typeof XMLHttpRequest, \
             std.open('/etc/passwd','r') === null, os.readdir('/')[1] !== 0]",
            Returned(r#"["undefined","undefined","undefined","undefined",true,true]"#),
        ),
        (
            "const a = Date.now(); for (let i = 0; i < 1000; i++) {} return Date.now() - a",
            Returned("0"),
        ),
    ]
}

#[test]
fn sim_code_sandbox_holds_every_bound_for_every_tenant() -> TestResult {
    for id in 0..TENANTS {
        for (program, expected) in hostile() {
            let mut tenant = Tenant::new(id);
            let bounds = tight();
            let run = ran(program, id, &bounds, &mut tenant)?;
            let owed = match expected {
                Expected::Stopped(bound) => CodeEnd::Bound(bound),
                Expected::Returned(text) => CodeEnd::Returned(lgwks_std::json::from_str(text)?),
            };
            assert_eq!(*run.end(), owed, "tenant {id}: {program}: {run:?}");
            assert!(
                number(&run, "/memory")? <= u64::try_from(bounds.memory)?,
                "tenant {id}: memory stays in its bound: {run:?}"
            );
            assert!(
                number(&run, "/fuel")? <= bounds.fuel,
                "tenant {id}: fuel: {run:?}"
            );
            assert!(
                tenant.reached.len() <= bounds.calls,
                "tenant {id}: no call past the bound reaches a tool: {run:?}"
            );
            assert_eq!(refusals(&run)?.len(), tenant.reached.len(), "{run:?}");
        }
    }
    Ok(())
}

#[test]
fn sim_code_sandbox_stops_on_the_wall_time_of_the_given_clock() -> TestResult {
    let mut reading = Duration::ZERO;
    let mut stepping = || {
        reading = reading.saturating_add(Duration::from_secs(1));
        reading
    };
    let mut bounds = Bounds::default();
    bounds.wall = Duration::from_secs(5);
    let run = run_code("for(;;){}", 1, &bounds, &mut stepping, &mut Tenant::new(1))?;
    assert_eq!(*run.end(), CodeEnd::Bound(Bound::Wall), "{run:?}");
    assert!(
        number(&run, "/fuel")? < bounds.fuel,
        "the clock stopped it before the fuel did: {run:?}"
    );
    Ok(())
}

#[test]
fn sim_code_sandbox_default_fuel_binds_a_tight_loop_within_the_wall_budget() -> TestResult {
    let bounds = Bounds::default();
    let mut reading = Duration::ZERO;
    let mut stepping = || {
        reading = reading.saturating_add(Duration::from_millis(1));
        reading
    };
    let run = run_code("for(;;){}", 1, &bounds, &mut stepping, &mut Tenant::new(1))?;
    assert_eq!(*run.end(), CodeEnd::Bound(Bound::Fuel), "{run:?}");
    assert!(
        number(&run, "/fuel")? <= bounds.fuel,
        "the default fuel bound ends the loop before the wall budget: {run:?}"
    );
    let mut still = || Duration::ZERO;
    let run = run_code("for(;;){}", 1, &bounds, &mut still, &mut Tenant::new(1))?;
    assert_eq!(*run.end(), CodeEnd::Bound(Bound::Fuel), "{run:?}");
    Ok(())
}

/// Tools that arm a flag when called, so a clock can move at exactly that point.
struct Arms<'flag>(&'flag Cell<bool>);

impl CodeTools for Arms<'_> {
    fn call(&mut self, _name: &str, _arguments: &Value) -> Result<Value, ToolRefused> {
        self.0.set(true);
        Ok(json!(1))
    }
}

#[test]
fn sim_code_sandbox_stops_when_the_clock_reads_exactly_the_wall_bound() -> TestResult {
    let mut bounds = tight();
    bounds.wall = Duration::from_secs(5);
    // The first read starts the run and the second follows its first fuel slice.
    let mut reads = 0_u32;
    let mut after_a_slice = || {
        reads = reads.saturating_add(1);
        match reads {
            2 => bounds.wall,
            _ => Duration::ZERO,
        }
    };
    let slice = run_code(
        "for(;;){}",
        1,
        &bounds,
        &mut after_a_slice,
        &mut Tenant::new(1),
    )?;
    assert_eq!(*slice.end(), CodeEnd::Bound(Bound::Wall), "{slice:?}");
    let called = Cell::new(false);
    let mut after_a_call = || match called.replace(false) {
        true => bounds.wall,
        false => Duration::ZERO,
    };
    let answered = run_code(
        "await tools.read({}); return 1",
        1,
        &bounds,
        &mut after_a_call,
        &mut Arms(&called),
    )?;
    assert_eq!(*answered.end(), CodeEnd::Bound(Bound::Wall), "{answered:?}");
    Ok(())
}

#[test]
fn sim_code_sandbox_ends_a_program_that_leaves_the_interpreter() -> TestResult {
    let run = ran(
        "std.exit(7); return 1",
        4,
        &Bounds::default(),
        &mut Tenant::new(4),
    )?;
    match *run.end() {
        CodeEnd::Threw(ref cause) => assert!(cause.contains("exit"), "{cause}"),
        ref other @ (CodeEnd::Returned(_) | CodeEnd::Bound(_) | _) => {
            return Err(format!("an exit returns nothing: {other:?}").into());
        }
    }
    Ok(())
}

#[test]
fn sim_code_sandbox_takes_output_of_exactly_its_bound() -> TestResult {
    let frame = "[\"done\",1]\n";
    let mut bounds = Bounds::default();
    bounds.output = frame.len();
    let at = ran("return 1", 5, &bounds, &mut Tenant::new(5))?;
    assert_eq!(*at.end(), CodeEnd::Returned(json!(1)), "{at:?}");
    bounds.output = frame.len().saturating_sub(1);
    let past = ran("return 1", 5, &bounds, &mut Tenant::new(5))?;
    assert_eq!(*past.end(), CodeEnd::Bound(Bound::Output), "{past:?}");
    Ok(())
}

#[test]
fn sim_code_sandbox_keeps_each_line_of_one_write_apart() -> TestResult {
    let run = ran(
        "std.out.puts('one\\ntwo\\n'); std.out.flush(); return 1",
        6,
        &Bounds::default(),
        &mut Tenant::new(6),
    )?;
    assert_eq!(*run.end(), CodeEnd::Returned(json!(1)), "{run:?}");
    assert_eq!(
        *run.to_json().at("/logs")?,
        json!(["one", "two"]),
        "{run:?}"
    );
    Ok(())
}

#[test]
fn sim_code_sandbox_refuses_a_program_past_its_size_before_it_runs() -> TestResult {
    let text = "return 1 + 1";
    let mut tenant = Tenant::new(2);
    let mut bounds = Bounds::default();
    bounds.program = text.len().saturating_sub(1);
    let run = ran(text, 2, &bounds, &mut tenant)?;
    assert_eq!(*run.end(), CodeEnd::Bound(Bound::Program), "{run:?}");
    assert_eq!(number(&run, "/fuel")?, 0, "nothing ran: {run:?}");
    bounds.program = text.len();
    let at = ran(text, 2, &bounds, &mut tenant)?;
    assert_eq!(*at.end(), CodeEnd::Returned(json!(2)), "{at:?}");
    Ok(())
}

/// One seed's program: reads in a drawn count, then an edit the gate refuses, drawn to be caught
/// or not.
fn drawn_program(seed: u64) -> Result<(String, bool), Box<dyn Error>> {
    let mut stream = Seeded::from_seed(seed);
    let reads = stream.below(4)?.saturating_add(1);
    let caught = stream.below(2)? == 0;
    let mut program = String::from("const seen = [Math.random(), Date.now()];\n");
    for read in 0..reads {
        writeln!(
            program,
            "seen.push((await tools.read({{path:'f{read}'}})).tenant);"
        )?;
    }
    program.push_str(match caught {
        true => {
            "try { await tools.edit({path:'a'}) } catch (e) { console.log('refused', e.code) }\n"
        }
        false => "await tools.edit({path:'a'});\n",
    });
    program.push_str("return seen;");
    Ok((program, caught))
}

#[test]
fn sim_code_sandbox_replays_one_seed_to_one_trace() -> TestResult {
    let mut traces = BTreeSet::new();
    for seed in 0..SEEDS {
        let (program, caught) = drawn_program(seed)?;
        let bounds = Bounds::default();
        let first = ran(&program, seed, &bounds, &mut Tenant::new(seed))?;
        let again = ran(&program, seed, &bounds, &mut Tenant::new(seed))?;
        let report = first.to_json();
        let trace = report.at("/trace")?.clone();
        assert_eq!(
            trace,
            *again.to_json().at("/trace")?,
            "seed {seed}: {first:?} {again:?}"
        );
        assert_eq!(
            number(&first, "/fuel")?,
            number(&again, "/fuel")?,
            "seed {seed}: same work"
        );
        assert!(
            traces.insert(trace.to_string()),
            "seed {seed}: its own trace: {first:?}"
        );
        match (first.end().clone(), caught) {
            (CodeEnd::Returned(_), true) => {
                assert_eq!(
                    *report.at("/logs")?,
                    json!(["refused denied"]),
                    "seed {seed}"
                );
            }
            (CodeEnd::Threw(cause), false) => {
                assert!(
                    cause.contains("the gate refused this call"),
                    "seed {seed}: {cause}"
                );
            }
            (other, _) => return Err(format!("seed {seed} caught={caught}: {other:?}").into()),
        }
        let refused = refusals(&first)?;
        assert_eq!(refused.last(), Some(&true), "seed {seed}: {first:?}");
        assert_eq!(
            refused.iter().filter(|refused| **refused).count(),
            1,
            "seed {seed}: only the edit was refused"
        );
    }
    Ok(())
}

#[test]
fn sim_code_sandbox_keeps_one_tenant_from_the_next() -> TestResult {
    let bounds = Bounds::default();
    for id in 0..TENANTS {
        let mut tenant = Tenant::new(id);
        let planted = ran(
            "const had = typeof globalThis.secret; globalThis.secret = 'mine'; \
             Array.prototype.leak = 1; return [had, (await tools.read({})).tenant]",
            7,
            &bounds,
            &mut tenant,
        )?;
        assert_eq!(
            *planted.end(),
            CodeEnd::Returned(json!(["undefined", id])),
            "tenant {id}: nothing of an earlier tenant is left: {planted:?}"
        );
        assert_eq!(tenant.reached, ["read {}"], "tenant {id}");
    }
    Ok(())
}

#[test]
fn sim_code_sandbox_gives_a_program_that_never_ends_no_result() -> TestResult {
    let run = ran(
        "await new Promise(() => {}); return 1",
        3,
        &Bounds::default(),
        &mut Tenant::new(3),
    )?;
    assert!(
        matches!(run.end(), CodeEnd::Threw(_)),
        "a program that never settles returns nothing: {run:?}"
    );
    Ok(())
}

/// Tools whose call number `at` answers with `reply` and moves the clock to `after`.
struct Late<'clock> {
    /// Calls that reached the tools.
    reached: u64,
    /// The call that passes the bound, from 0.
    at: u64,
    /// What that call answers.
    reply: String,
    /// The time once that call has answered.
    after: Duration,
    /// The clock the run reads.
    clock: &'clock Cell<Duration>,
}

impl CodeTools for Late<'_> {
    fn call(&mut self, _name: &str, _arguments: &Value) -> Result<Value, ToolRefused> {
        let turn = self.reached;
        self.reached = turn.saturating_add(1);
        if turn != self.at {
            return Ok(json!(1));
        }
        self.clock.set(self.after);
        Ok(Value::from(self.reply.as_str()))
    }
}

/// A program writes up to 8 edit frames in one write and one of them answers past the input bound, or past the
/// wall time (CWE-400). The edits still queued must never reach a tool: each is an effect on the
/// person's files made after the run was over.
#[test]
fn sim_code_sandbox_calls_no_tool_after_a_batch_passes_its_bound() -> TestResult {
    let mut draw = Seeded::from_seed(1045);
    for round in 0..SEEDS {
        let batch = draw.below(8)?.saturating_add(1);
        let at = draw.below(batch)?;
        let mut program = String::from("std.out.puts('");
        for turn in 0..batch {
            write!(program, "[\"call\",\"edit\",{{\"i\":{turn}}}]\\n")?;
        }
        program.push_str("'); std.out.flush(); return 1");
        let mut bounds = tight();
        bounds.wall = Duration::from_secs(5);
        let flood = bounds
            .program
            .saturating_mul(6)
            .saturating_add(bounds.output);
        for (reply, after, bound) in [
            ("x".repeat(flood), Duration::ZERO, Bound::Output),
            (String::new(), bounds.wall, Bound::Wall),
        ] {
            let clock = Cell::new(Duration::ZERO);
            let mut tools = Late {
                reached: 0,
                at,
                reply,
                after,
                clock: &clock,
            };
            let run = run_code(&program, round, &bounds, &mut || clock.get(), &mut tools)?;
            assert_eq!(
                *run.end(),
                CodeEnd::Bound(bound),
                "call {at} of {batch}: {run:?}"
            );
            assert_eq!(
                tools.reached,
                at.saturating_add(1),
                "call {at} of {batch} passed {bound:?} and a later one still reached a tool: {run:?}"
            );
            assert_eq!(
                u64::try_from(refusals(&run)?.len())?,
                tools.reached,
                "the report lists each call that ran: {run:?}"
            );
        }
    }
    Ok(())
}
