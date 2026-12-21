//! The code mode sandbox (larry#828, ADR 0232): one program the model wrote, run once in an
//! interpreted QuickJS with a bound on everything it can spend. The program reaches what the
//! module's WASI imports give it, and none of them is a file, a socket or a real clock. Each tool
//! call leaves the interpreter, is answered by the caller's [`CodeTools`] and resumes it.

mod host;

use std::io::Read as _;
use std::sync::OnceLock;
use std::time::Duration;

use lgwks_macros::Error;
use lgwks_std::hash::Hasher;
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::{DrawError, Seeded};
use ruzstd::decoding::StreamingDecoder;
use wasmi::{
    CompilationMode, Config, Engine, Linker, Module, Store, TrapCode, TypedResumableCall, Val,
};

use host::Host;

/// The quickjs-ng v0.18.0 `qjs-wasi.wasm` release artifact, zstd-compressed.
const PACKED: &[u8] = include_bytes!("../../assets/quickjs/qjs-wasi.wasm.zst");

/// The size of the unpacked module, the most the unpacking reads.
const MODULE_BYTES: u64 = 1_571_399;

/// The fuel the interpreter spends between two looks at the clock.
const SLICE: u64 = 10_000_000;

/// The deepest chain of calls inside the interpreter.
const DEPTH: usize = 1_024;

/// 2000-01-01T00:00:00Z in nanoseconds: the earliest time a program is told.
const EPOCH_NS: u64 = 946_684_800_000_000_000;

/// The span after [`EPOCH_NS`] a seed places the program's clock in: one year.
const YEAR_NS: u64 = 31_536_000_000_000_000;

/// What one program may spend. Each is a hard stop with a `code_bound` event.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Bounds {
    /// Elapsed time, read between fuel slices and after each tool call.
    pub wall: Duration,
    /// Interpreter fuel, which stops one program at the same place on every host. It is not an
    /// instruction count: a JavaScript loop pass spends about 170,000 units and a step inside a
    /// built-in far fewer, so [`Bounds::wall`] is what ends long built-ins (ADR 0232). The
    /// default is 2^37: at the measured ~83 G units/s on the Oracle box that is ~1.7 s, well
    /// inside the 30 s wall budget.
    pub fuel: u64,
    /// Bytes of linear memory.
    pub memory: usize,
    /// Bytes the program writes: its logs, tool arguments and result together.
    pub output: usize,
    /// Tool calls.
    pub calls: usize,
    /// Bytes of program text.
    pub program: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            wall: Duration::from_secs(30),
            fuel: 1 << 37,
            memory: 64 << 20,
            output: 256 << 10,
            calls: 256,
            program: 64 << 10,
        }
    }
}

/// The bound a program was stopped by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Bound {
    /// [`Bounds::wall`].
    Wall,
    /// [`Bounds::fuel`].
    Fuel,
    /// [`Bounds::memory`].
    Memory,
    /// [`Bounds::output`].
    Output,
    /// [`Bounds::calls`].
    Calls,
    /// The interpreter's call depth.
    Depth,
    /// [`Bounds::program`].
    Program,
}

impl Bound {
    /// The name in a `code_bound` event and the number it was set to; wall time in milliseconds.
    fn event(self, bounds: &Bounds) -> Value {
        let (name, limit) = match self {
            Self::Wall => ("wall", bounds.wall.as_millis().to_string()),
            Self::Fuel => ("fuel", bounds.fuel.to_string()),
            Self::Memory => ("memory", bounds.memory.to_string()),
            Self::Output => ("output", bounds.output.to_string()),
            Self::Calls => ("calls", bounds.calls.to_string()),
            Self::Depth => ("depth", DEPTH.to_string()),
            Self::Program => ("program", bounds.program.to_string()),
        };
        json!({"event": "code_bound", "bound": name, "limit": limit})
    }
}

/// How one program ended.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum CodeEnd {
    /// It ran to its end and returned this value.
    Returned(Value),
    /// It threw, or ended without a result.
    Threw(String),
    /// It was stopped at a bound.
    Bound(Bound),
}

/// A tool's refusal, which the program sees as a thrown `ToolRefused` with a `code`.
#[derive(Debug, Clone)]
pub struct ToolRefused {
    /// The refusal's kind, one word.
    code: String,
    /// What a person reads.
    message: String,
}

impl ToolRefused {
    /// A refusal of kind `code` saying `message`.
    #[must_use]
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }
}

/// The tools one program may call.
pub trait CodeTools {
    /// Answers one call.
    ///
    /// # Errors
    ///
    /// The refusal the program is to see.
    fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ToolRefused>;
}

/// One call a program made.
#[derive(Debug, Clone)]
struct Call {
    /// The tool it named.
    name: String,
    /// BLAKE3 of the arguments' JSON text.
    arguments: String,
    /// BLAKE3 of the answer the program was given.
    result: String,
    /// Whether the tool refused.
    refused: bool,
}

/// What one program did.
#[derive(Debug, Clone)]
pub struct CodeRun {
    /// BLAKE3 of the program text.
    program: String,
    /// The seed of its clock and randomness.
    seed: u64,
    /// Its tool calls, in order.
    calls: Vec<Call>,
    /// What it printed, one entry a line.
    logs: Vec<String>,
    /// How it ended.
    end: CodeEnd,
    /// The fuel it spent.
    fuel: u64,
    /// The linear memory it held at its end, which never shrinks.
    memory: usize,
    /// The bounds it ran under.
    bounds: Bounds,
}

impl CodeRun {
    /// How it ended.
    #[must_use]
    pub fn end(&self) -> &CodeEnd {
        &self.end
    }

    /// The run as JSON; a stop at a bound is a `code_bound` event. `calls` holds each tool call,
    /// `logs` each printed line, `fuel` and `memory` what it spent, and `trace` one hash over what
    /// it was and did.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut report = self.facts();
        if let Some(members) = report.as_object_mut() {
            members.insert("trace".to_owned(), Value::from(self.trace()));
            members.insert("fuel".to_owned(), Value::from(self.fuel));
            members.insert("memory".to_owned(), Value::from(self.memory));
        }
        report
    }

    /// BLAKE3 over what the program was and did: one seed and one set of tool answers give one.
    fn trace(&self) -> String {
        digest(&self.facts().to_string())
    }

    /// The members the trace covers.
    fn facts(&self) -> Value {
        let end = match self.end {
            CodeEnd::Returned(ref value) => json!({"returned": value}),
            CodeEnd::Threw(ref cause) => json!({"threw": cause}),
            CodeEnd::Bound(bound) => bound.event(&self.bounds),
        };
        let calls: Vec<Value> = self
            .calls
            .iter()
            .map(|call| {
                json!({
                    "name": call.name,
                    "arguments": call.arguments,
                    "result": call.result,
                    "refused": call.refused,
                })
            })
            .collect();
        json!({
            "program": self.program,
            "seed": self.seed,
            "calls": calls,
            "logs": self.logs,
            "end": end,
        })
    }
}

/// Why no program could be run at all.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CodeError {
    /// The interpreter refused the module or a step of it.
    #[error("the code sandbox interpreter failed: {0}")]
    Engine(#[from] wasmi::Error),
    /// The embedded module has no zstd frame.
    #[error("the embedded module could not be opened: {0}")]
    Frame(#[from] ruzstd::decoding::errors::FrameDecoderError),
    /// The embedded module could not be unpacked.
    #[error("the embedded module could not be unpacked: {0}")]
    Unpack(#[from] std::io::Error),
    /// The seeded stream refused a draw.
    #[error("the code sandbox seed was refused: {0}")]
    Seed(#[from] DrawError),
    /// A value could not be written as JSON.
    #[error("the code sandbox could not write JSON: {0}")]
    Json(#[from] json::Error),
}

/// BLAKE3 of `text`, as 64 hex characters.
fn digest(text: &str) -> String {
    Hasher::new().update(text.as_bytes()).finalize().to_hex()
}

/// Unpacks the module.
fn unpacked() -> Result<Vec<u8>, CodeError> {
    let mut wasm = Vec::new();
    StreamingDecoder::new(PACKED)?
        .take(MODULE_BYTES)
        .read_to_end(&mut wasm)?;
    Ok(wasm)
}

/// The interpreter and the compiled module, made once a process. Compiled whole, so no run pays
/// fuel for translation and every run of one program spends the same.
fn compiled() -> Result<&'static (Engine, Module), CodeError> {
    static COMPILED: OnceLock<(Engine, Module)> = OnceLock::new();
    if let Some(made) = COMPILED.get() {
        return Ok(made);
    }
    let mut config = Config::default();
    config
        .consume_fuel(true)
        .compilation_mode(CompilationMode::Eager)
        .set_max_recursion_depth(DEPTH);
    let interpreter = Engine::new(&config);
    let module = Module::new(&interpreter, &unpacked()?)?;
    // Two first runs may both compile; one pair is kept, engine and module together.
    Ok(COMPILED.get_or_init(|| (interpreter, module)))
}

/// The end a trap that no host function raised stands for.
fn trapped(error: &wasmi::Error) -> CodeEnd {
    match error.as_trap_code() {
        Some(TrapCode::GrowthOperationLimited) => CodeEnd::Bound(Bound::Memory),
        Some(TrapCode::StackOverflow) => CodeEnd::Bound(Bound::Depth),
        Some(_) | None => CodeEnd::Threw(format!("the program stopped the sandbox: {error}")),
    }
}

/// Answers the calls the program is waiting on, and records each. Ends at the first call after
/// which a bound is passed, `late` being the wall time's, so no later one reaches a tool.
fn answer(
    host: &mut Host,
    tools: &mut dyn CodeTools,
    calls: &mut Vec<Call>,
    late: &mut dyn FnMut() -> bool,
) -> Result<Option<Bound>, CodeError> {
    while let Some((name, arguments)) = host.pending.pop_front() {
        let (reply, refused) = match tools.call(&name, &arguments) {
            Ok(value) => (json!([true, value]), false),
            Err(refusal) => (json!([false, refusal.code, refusal.message]), true),
        };
        let reply = json::to_string(&reply)?;
        calls.push(Call {
            name,
            arguments: digest(&arguments.to_string()),
            result: digest(&reply),
            refused,
        });
        host.reply(&reply);
        if host.stopped.is_some() {
            return Ok(host.stopped);
        }
        if late() {
            return Ok(Some(Bound::Wall));
        }
    }
    Ok(None)
}

/// Runs the instantiated program to its end or to a bound, answering its calls.
fn drive(
    store: &mut Store<Host>,
    module: &Module,
    elapsed: &mut dyn FnMut() -> Duration,
    tools: &mut dyn CodeTools,
    run: &mut CodeRun,
) -> Result<CodeEnd, CodeError> {
    let bounds = run.bounds;
    let started = elapsed();
    let mut granted = SLICE.min(bounds.fuel);
    store.set_fuel(granted)?;
    let mut linker = Linker::new(store.engine());
    host::link(&mut linker, module)?;
    let instance = match linker.instantiate_and_start(&mut *store, module) {
        Ok(instance) => instance,
        Err(error) => return Ok(trapped(&error)),
    };
    let start = instance.get_typed_func::<(), ()>(&*store, "_start")?;
    let mut call = start.call_resumable(&mut *store, ());
    let stopped = loop {
        let state = match call {
            Ok(state) => state,
            Err(error) => break Some(trapped(&error)),
        };
        call = match state {
            TypedResumableCall::Finished(()) => break None,
            TypedResumableCall::OutOfFuel(paused) => {
                let used = granted.saturating_sub(store.get_fuel()?);
                let need = paused.required_fuel().max(1);
                let left = bounds.fuel.saturating_sub(used);
                // Fuel that cannot pay the next step would pause on it for ever.
                if left.checked_sub(need).is_none() {
                    break Some(CodeEnd::Bound(Bound::Fuel));
                }
                if elapsed().saturating_sub(started) >= bounds.wall {
                    break Some(CodeEnd::Bound(Bound::Wall));
                }
                let grant = SLICE.max(need).min(left);
                store.set_fuel(grant)?;
                granted = used.saturating_add(grant);
                paused.resume(&mut *store)
            }
            TypedResumableCall::HostTrap(paused) => {
                // A call to answer; anything else a host function raised ends the program.
                if store.data().stopped.is_some() || store.data().pending.is_empty() {
                    break Some(trapped(paused.host_error()));
                }
                let mut late = || elapsed().saturating_sub(started) >= bounds.wall;
                let passed = answer(store.data_mut(), tools, &mut run.calls, &mut late)?;
                if let Some(bound) = passed {
                    break Some(CodeEnd::Bound(bound));
                }
                paused.resume(&mut *store, &[Val::I32(0)])
            }
        };
    };
    run.fuel = granted.saturating_sub(store.get_fuel()?);
    if let Some(memory) = instance.get_memory(&*store, "memory") {
        run.memory = memory.data_size(&*store);
    }
    // A bound the host raised, then the loop's bound, then what the program reported.
    let host = store.data_mut();
    if let Some(bound) = host.stopped.take() {
        return Ok(CodeEnd::Bound(bound));
    }
    Ok(match (stopped, host.ended.take()) {
        (Some(CodeEnd::Bound(bound)), _) => CodeEnd::Bound(bound),
        (_, Some(reported)) => reported,
        (Some(trap), None) => trap,
        (None, None) => CodeEnd::Threw("the program ended without a result".to_owned()),
    })
}

/// Runs `program` once, in a sandbox of its own, under `bounds`.
///
/// `seed` alone sets the program's clock and randomness. `elapsed` is read for the wall bound
/// only. `tools` answers each call the program makes.
///
/// # Errors
///
/// The sandbox could not start. A program that throws or passes a bound is a [`CodeRun`].
pub fn run_code(
    program: &str,
    seed: u64,
    bounds: &Bounds,
    elapsed: &mut dyn FnMut() -> Duration,
    tools: &mut dyn CodeTools,
) -> Result<CodeRun, CodeError> {
    let mut run = CodeRun {
        program: digest(program),
        seed,
        calls: Vec::new(),
        logs: Vec::new(),
        end: CodeEnd::Bound(Bound::Program),
        fuel: 0,
        memory: 0,
        bounds: *bounds,
    };
    if program.len() > bounds.program {
        return Ok(run);
    }
    let made = compiled()?;
    let clock = EPOCH_NS.saturating_add(Seeded::from_seed(seed).below(YEAR_NS)?);
    let mut host = Host::new(bounds, clock);
    host.reply(&json::to_string(&Value::from(program))?);
    let mut store = Store::new(&made.0, host);
    store.limiter(|host| &mut host.limits);
    run.end = drive(&mut store, &made.1, elapsed, tools, &mut run)?;
    run.logs = std::mem::take(&mut store.data_mut().logs);
    Ok(run)
}

#[cfg(test)]
mod tests {
    use lgwks_std::hash::Hasher;

    use super::{CodeError, MODULE_BYTES, unpacked};

    #[test]
    fn the_embedded_module_is_the_pinned_release() -> Result<(), CodeError> {
        let wasm = unpacked()?;
        assert_eq!(u64::try_from(wasm.len()), Ok(MODULE_BYTES), "its size");
        assert_eq!(
            Hasher::new().update(&wasm).finalize().to_hex(),
            "5f6258920e536f1d42537f51e7aaaca23bd8b57a4b84a972a59eea53a78d81c5",
            "the quickjs-ng v0.18.0 release artifact"
        );
        Ok(())
    }
}
