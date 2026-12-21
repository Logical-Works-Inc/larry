//! What the interpreter's module can ask of its host: its WASI imports, and nothing else.
//!
//! The program's input is a queue of lines the host fills: the program first, then one reply for
//! each call. Its output is read a line at a time; a line is a call, a log, the result or a throw.
//! No import opens, reads or writes a file or a socket: no descriptor is preopened, and every
//! other import answers `EBADF`.

use std::collections::VecDeque;

use lgwks_std::json::{self, Value};
use wasmi::{
    Caller, Error, Extern, ExternType, Linker, Memory, Module, StoreLimits, StoreLimitsBuilder, Val,
};

use super::{Bound, Bounds, CodeEnd};

/// The script that runs the program: the program is the body of an async function with `tools`
/// and `console`, and each line the script writes is a call, a log, the result or a throw. It is
/// no boundary: the module's imports are.
const BOOTSTRAP: &str = r#"(() => {
  const input = std.in;
  const output = std.out;
  const { stringify, parse } = JSON;
  const send = (frame) => { output.puts(stringify(frame) + "\n"); output.flush(); };
  const show = (value) => typeof value === "string" ? value : (stringify(value) ?? String(value));
  const log = (...parts) => send(["log", parts.map(show).join(" ")]);
  const call = (name, given) => {
    send(["call", name, given === undefined ? {} : given]);
    const [answered, value, message] = parse(input.getline());
    if (answered) return value;
    const refusal = new Error(message);
    refusal.name = "ToolRefused";
    refusal.code = value;
    throw refusal;
  };
  const tools = new Proxy({}, { get: (_, name) => async (given) => call(String(name), given) });
  const AsyncFunction = (async () => {}).constructor;
  const program = parse(input.getline());
  const console = { log, info: log, warn: log, error: log, debug: log };
  new AsyncFunction("tools", "console", program)(tools, console)
    .then((value) => send(["done", value ?? null]))
    .catch((error) => send(["threw", String(error)]));
})();
"#;

/// The command line of the interpreter.
const ARGUMENTS: [&str; 4] = ["qjs", "--std", "-e", BOOTSTRAP];

/// The one WASI namespace the module imports from.
const WASI: &str = "wasi_snapshot_preview1";

/// The WASI error number for a descriptor that is not open.
const EBADF: i32 = 8;

/// The WASI error number for an invalid argument, such as an oversized iovec count.
const EINVAL: i32 = 28;

/// The most iovec entries one scatter or gather call may present.
const MAX_IOVECS: usize = 1_024;

/// What a host function ends the interpreter's turn with: a call to answer, or a bound. The
/// state of the [`Host`] says which, so the error carries only these words.
const PAUSE: &str = "the sandbox paused the program";

/// One sandbox's state: one store, one run, one tenant.
#[derive(Debug)]
pub(super) struct Host {
    /// The linear memory limit; passing it traps.
    pub(super) limits: StoreLimits,
    /// The nanoseconds every clock reads: the seed's, and still.
    clock: u64,
    /// The lines the program has yet to read.
    input: VecDeque<u8>,
    /// Most bytes [`Host::input`] may hold: the program JSON-encoded (at most six bytes per
    /// byte), the output bound, and framing.
    input_limit: usize,
    /// The unfinished line of standard output, then of standard error.
    lines: [Vec<u8>; 2],
    /// Bytes the program has written.
    written: usize,
    /// Calls the program has made.
    called: usize,
    /// The bounds of this run.
    bounds: Bounds,
    /// Calls waiting for their answers.
    pub(super) pending: VecDeque<(String, Value)>,
    /// What the program printed.
    pub(super) logs: Vec<String>,
    /// The result or throw the program reported.
    pub(super) ended: Option<CodeEnd>,
    /// The bound a host function stopped the program at.
    pub(super) stopped: Option<Bound>,
}

impl Host {
    /// A sandbox under `bounds` whose clock reads `clock`.
    pub(super) fn new(bounds: &Bounds, clock: u64) -> Self {
        Self {
            limits: StoreLimitsBuilder::new()
                .memory_size(bounds.memory)
                .trap_on_grow_failure(true)
                .build(),
            clock,
            input: VecDeque::new(),
            input_limit: bounds
                .program
                .saturating_mul(6)
                .saturating_add(bounds.output)
                .saturating_add(3),
            lines: [Vec::new(), Vec::new()],
            written: 0,
            called: 0,
            bounds: *bounds,
            pending: VecDeque::new(),
            logs: Vec::new(),
            ended: None,
            stopped: None,
        }
    }

    /// Queues one line for the program to read, within the input byte bound.
    pub(super) fn reply(&mut self, line: &str) {
        let needed = line.len().saturating_add(1);
        if self.input.len().saturating_add(needed) > self.input_limit {
            self.stopped = Some(Bound::Output);
            return;
        }
        self.input.extend(line.bytes());
        self.input.push_back(b'\n');
    }

    /// Takes one finished line: a frame of the script on stdout, or text the program printed
    /// itself on stdout or stderr.
    fn line(&mut self, stream: usize, line: &[u8]) -> Result<(), Bound> {
        let text = String::from_utf8_lossy(line).into_owned();
        if stream != 1 {
            self.logs.push(text);
            return Ok(());
        }
        let Ok(frame) = json::from_str::<Vec<Value>>(&text) else {
            self.logs.push(text);
            return Ok(());
        };
        let mut parts = frame.into_iter();
        let kind = parts.next();
        match (
            kind.as_ref().and_then(Value::as_str),
            parts.next(),
            parts.next(),
        ) {
            (Some("call"), Some(Value::String(name)), Some(arguments)) => {
                if self.called >= self.bounds.calls {
                    return Err(Bound::Calls);
                }
                self.called = self.called.saturating_add(1);
                self.pending.push_back((name.to_string(), arguments));
            }
            (Some("log"), Some(Value::String(message)), None) => {
                self.logs.push(message.to_string());
            }
            (Some("done"), Some(value), None) => {
                if self.ended.is_none() {
                    self.ended = Some(CodeEnd::Returned(value));
                }
            }
            (Some("threw"), Some(Value::String(cause)), None) => {
                if self.ended.is_none() {
                    self.ended = Some(CodeEnd::Threw(cause.to_string()));
                }
            }
            _ => self.logs.push(text),
        }
        Ok(())
    }

    /// Takes bytes the program wrote to `stream`, 1 or 2, within the output bound.
    fn take(&mut self, stream: usize, bytes: &[u8]) -> Result<(), Bound> {
        self.written = self.written.saturating_add(bytes.len());
        if self.written > self.bounds.output {
            return Err(Bound::Output);
        }
        for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
            let Some(held) = self.lines.get_mut(stream.saturating_sub(1)) else {
                break;
            };
            match piece.strip_suffix(b"\n") {
                Some(end) => {
                    held.extend_from_slice(end);
                    let line = std::mem::take(held);
                    self.line(stream, &line)?;
                }
                None => held.extend_from_slice(piece),
            }
        }
        Ok(())
    }
}

/// The module's memory, which every pointer argument indexes.
fn memory(caller: &Caller<'_, Host>) -> Result<Memory, Error> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| Error::new("the module exports no memory"))
}

/// A guest pointer or length as a host index.
fn index(value: i32) -> Result<usize, Error> {
    usize::try_from(value.cast_unsigned()).map_err(|cause| Error::new(cause.to_string()))
}

/// Writes `bytes` at the guest address `at`.
fn put(caller: &mut Caller<'_, Host>, at: usize, bytes: &[u8]) -> Result<(), Error> {
    let memory = memory(caller)?;
    memory.write(caller, at, bytes).map_err(Error::from)
}

/// Writes a size as the guest's 32 bits at `at`.
fn put_size(caller: &mut Caller<'_, Host>, at: i32, size: usize) -> Result<(), Error> {
    let size = u32::try_from(size).map_err(|cause| Error::new(cause.to_string()))?;
    put(caller, index(at)?, &size.to_le_bytes())
}

/// The buffers of a scatter or gather call, each as an address and a length; an oversized count
/// is refused with a WASI errno instead of being allocated.
enum Iovecs {
    /// The table's entries.
    Ready(Vec<(usize, usize)>),
    /// The WASI errno the call answers.
    Refused(i32),
}

/// The buffers of a scatter or gather call, each as an address and a length.
fn buffers(caller: &Caller<'_, Host>, table: i32, count: i32) -> Result<Iovecs, Error> {
    let count = index(count)?;
    if count > MAX_IOVECS {
        return Ok(Iovecs::Refused(EINVAL));
    }
    let memory = memory(caller)?;
    let start = index(table)?;
    let bytes = memory
        .data(caller)
        .get(start..start.saturating_add(count.saturating_mul(8)))
        .ok_or_else(|| Error::new("a buffer table outside the memory"))?;
    let (entries, _) = bytes.as_chunks::<8>();
    let entries = entries
        .iter()
        .map(|entry| {
            let [a0, a1, a2, a3, l0, l1, l2, l3] = *entry;
            Ok((
                index(i32::from_le_bytes([a0, a1, a2, a3]))?,
                index(i32::from_le_bytes([l0, l1, l2, l3]))?,
            ))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Iovecs::Ready(entries))
}

/// `fd_write`: standard output and error only.
fn write(
    mut caller: Caller<'_, Host>,
    stream: i32,
    table: i32,
    count: i32,
    written: i32,
) -> Result<i32, Error> {
    let stream = index(stream)?;
    if !(1..=2).contains(&stream) {
        return Ok(EBADF);
    }
    let mut total = 0_usize;
    let entries = match buffers(&caller, table, count)? {
        Iovecs::Ready(entries) => entries,
        Iovecs::Refused(errno) => return Ok(errno),
    };
    for (at, length) in entries {
        total = total.saturating_add(length);
        let memory = memory(&caller)?;
        let (data, host) = memory.data_and_store_mut(&mut caller);
        let bytes = data
            .get(at..at.saturating_add(length))
            .ok_or_else(|| Error::new("a buffer outside the memory"))?;
        // Judged against the bound before the host keeps any of it.
        if let Err(bound) = host.take(stream, bytes) {
            host.stopped = Some(bound);
            return Err(Error::new(PAUSE));
        }
    }
    put_size(&mut caller, written, total)?;
    match caller.data().pending.is_empty() {
        true => Ok(0),
        false => Err(Error::new(PAUSE)),
    }
}

/// `fd_read`: standard input only, from the queue the host fills; empty is the end of input.
fn read(
    mut caller: Caller<'_, Host>,
    stream: i32,
    table: i32,
    count: i32,
    read: i32,
) -> Result<i32, Error> {
    if stream != 0 {
        return Ok(EBADF);
    }
    let mut total = 0_usize;
    let entries = match buffers(&caller, table, count)? {
        Iovecs::Ready(entries) => entries,
        Iovecs::Refused(errno) => return Ok(errno),
    };
    let memory = memory(&caller)?;
    for (at, length) in entries {
        let taken = length.min(caller.data().input.len());
        if taken == 0 {
            continue;
        }
        let (data, host) = memory.data_and_store_mut(&mut caller);
        let target = data
            .get_mut(at..at.saturating_add(taken))
            .ok_or_else(|| Error::new("a buffer outside the memory"))?;
        let (first, second) = host.input.as_slices();
        let first_taken = first.len().min(taken);
        let Some(source) = first.get(..first_taken) else {
            return Err(Error::new("the input queue's first slice is too short"));
        };
        let Some(slot) = target.get_mut(..first_taken) else {
            return Err(Error::new("a buffer outside the memory"));
        };
        for (slot, byte) in slot.iter_mut().zip(source) {
            *slot = *byte;
        }
        let second_taken = taken.saturating_sub(first_taken);
        if second_taken > 0 {
            let Some(source) = second.get(..second_taken) else {
                return Err(Error::new("the input queue's second slice is too short"));
            };
            let Some(slot) = target.get_mut(first_taken..taken) else {
                return Err(Error::new("a buffer outside the memory"));
            };
            for (slot, byte) in slot.iter_mut().zip(source) {
                *slot = *byte;
            }
        }
        let removed = host.input.drain(..taken).count();
        total = total.saturating_add(removed);
    }
    put_size(&mut caller, read, total)?;
    Ok(0)
}

/// `args_sizes_get`: how many arguments, and their bytes with each NUL.
fn argument_sizes(mut caller: Caller<'_, Host>, count: i32, bytes: i32) -> Result<i32, Error> {
    let size = ARGUMENTS.iter().fold(0_usize, |size, argument| {
        size.saturating_add(argument.len()).saturating_add(1)
    });
    put_size(&mut caller, count, ARGUMENTS.len())?;
    put_size(&mut caller, bytes, size)?;
    Ok(0)
}

/// `args_get`: the interpreter's command line.
fn arguments(mut caller: Caller<'_, Host>, table: i32, buffer: i32) -> Result<i32, Error> {
    let table = index(table)?;
    let mut at = index(buffer)?;
    for (position, argument) in ARGUMENTS.iter().enumerate() {
        let pointer = u32::try_from(at).map_err(|cause| Error::new(cause.to_string()))?;
        let slot = table.saturating_add(position.saturating_mul(4));
        put(&mut caller, slot, &pointer.to_le_bytes())?;
        put(&mut caller, at, argument.as_bytes())?;
        at = at.saturating_add(argument.len());
        put(&mut caller, at, &[0])?;
        at = at.saturating_add(1);
    }
    Ok(0)
}

/// `environ_sizes_get`: the program has no environment.
fn environment_sizes(mut caller: Caller<'_, Host>, count: i32, bytes: i32) -> Result<i32, Error> {
    put_size(&mut caller, count, 0)?;
    put_size(&mut caller, bytes, 0)?;
    Ok(0)
}

/// `clock_time_get`: every clock reads the seed's time and stands still.
fn clock(mut caller: Caller<'_, Host>, _: i32, _: i64, out: i32) -> Result<i32, Error> {
    let now = caller.data().clock.to_le_bytes();
    put(&mut caller, index(out)?, &now)?;
    Ok(0)
}

/// The imports served below; every other the module asks for answers `EBADF`.
const SERVED: [&str; 8] = [
    "fd_write",
    "fd_read",
    "args_sizes_get",
    "args_get",
    "environ_sizes_get",
    "environ_get",
    "clock_time_get",
    "proc_exit",
];

/// Gives `module` its imports: the few that are served, and `EBADF` for every other.
pub(super) fn link(linker: &mut Linker<Host>, module: &Module) -> Result<(), Error> {
    linker
        .func_wrap(WASI, "fd_write", write)?
        .func_wrap(WASI, "fd_read", read)?
        .func_wrap(WASI, "args_sizes_get", argument_sizes)?
        .func_wrap(WASI, "args_get", arguments)?
        .func_wrap(WASI, "environ_sizes_get", environment_sizes)?
        .func_wrap(WASI, "environ_get", |_: i32, _: i32| 0_i32)?
        .func_wrap(WASI, "clock_time_get", clock)?
        .func_wrap(WASI, "proc_exit", |status: i32| -> Result<(), Error> {
            Err(Error::i32_exit(status))
        })?;
    for import in module.imports() {
        // Only a function can be given here; any other import fails the instantiation.
        if let ExternType::Func(ref signature) = *import.ty()
            && !(import.module() == WASI && SERVED.contains(&import.name()))
        {
            linker.func_new(
                import.module(),
                import.name(),
                signature.clone(),
                |_, _, results| {
                    if let Some(status) = results.first_mut() {
                        *status = Val::I32(EBADF);
                    }
                    Ok(())
                },
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_stops_at_the_input_bound() {
        let bounds = Bounds {
            program: 0,
            output: 0,
            ..Bounds::default()
        };
        let mut host = Host::new(&bounds, 0);
        host.reply("xx");
        assert_eq!(host.input.len(), 3, "two bytes and a newline fit the bound");
        assert!(host.stopped.is_none());
        host.reply("");
        assert_eq!(host.input.len(), 3, "one more byte does not fit");
        assert_eq!(host.stopped, Some(Bound::Output));
    }

    #[test]
    fn stderr_never_parses_frames_and_the_end_latches_once() {
        let bounds = Bounds::default();
        let mut host = Host::new(&bounds, 0);
        assert!(host.take(2, b"[\"done\",null]\n").is_ok());
        assert!(host.ended.is_none(), "stderr cannot end the program");
        assert_eq!(host.logs, ["[\"done\",null]".to_owned()]);
        assert!(host.take(1, b"[\"done\",null]\n").is_ok());
        assert!(host.take(1, b"[\"threw\",\"later\"]\n").is_ok());
        assert_eq!(host.ended, Some(CodeEnd::Returned(Value::Null)));
    }
}
