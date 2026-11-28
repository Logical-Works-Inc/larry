//! One hundred concurrent requests through the real reader, runners and writer,
//! one task of which never ends on its own (larry#506).
//!
//! Source: MCP 2025-11-25 (stdio, Cancellation) and CWE-400 (uncontrolled
//! resource consumption). One seed drives the mix of `ping`, `tools/list`, task
//! calls and reused ids. The client sends the next frame of the first half only
//! once every line it is owed was written, so a held task that delayed any reply
//! would stop the client; the second half sends one hundred task calls at once.

use std::error::Error;
use std::io::{self, BufRead, Read, Write};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use lgwks_bot::kernel::clock::Clock;
use lgwks_std::json::{self, Value, json};

use super::super::super::tools::{self, Executor};
use super::super::super::{serve_with, wire};
use super::super::{MAX_HELD, locked};
use super::rng::Rng;
use crate::executor::{Settings, Task, Watch, sim_tree};
use crate::faults::Faults;

/// What the simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Seeds the sweep runs, each twice.
const SEEDS: u64 = 32;
/// Requests of each half.
const REQUESTS: usize = 100;
/// The bound on a wait that only a broken server reaches; it decides no pass.
const PATIENCE: Duration = Duration::from_secs(30);
/// The acceptance command that marks a task which ends only on its cancel.
const HOLDS: &str = "hold";

/// Everything the server wrote, and a signal for each line.
#[derive(Default)]
struct Wire {
    /// The bytes written.
    bytes: Mutex<Vec<u8>>,
    /// Signalled after each write.
    wrote: Condvar,
}

impl Wire {
    /// Waits until `lines` whole lines were written.
    fn await_lines(&self, lines: usize) -> io::Result<()> {
        let short =
            |bytes: &mut Vec<u8>| bytes.iter().filter(|&&byte| byte == b'\n').count() < lines;
        let waited = match self
            .wrote
            .wait_timeout_while(locked(&self.bytes), PATIENCE, short)
        {
            Ok((_, waited)) => waited,
            Err(poisoned) => poisoned.into_inner().1,
        };
        if waited.timed_out() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("line {lines} was never written: a held task delayed it"),
            ));
        }
        Ok(())
    }
}

impl Write for &Wire {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        locked(&self.bytes).extend_from_slice(bytes);
        self.wrote.notify_all();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// One frame the client sends, and the lines it waits for before sending it.
struct Sent {
    /// The line, newline included.
    line: Vec<u8>,
    /// Lines that must be written first.
    after: usize,
}

/// A client that holds each frame back until its lines are written.
struct Client<'wire> {
    /// The frames still to send.
    frames: std::vec::IntoIter<Sent>,
    /// What is left of the frame being read.
    current: Vec<u8>,
    /// Where the replies appear.
    wire: &'wire Wire,
}

impl Read for Client<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = self.fill_buf()?.read(out)?;
        self.consume(count);
        Ok(count)
    }
}

impl BufRead for Client<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.current.is_empty()
            && let Some(next) = self.frames.next()
        {
            self.wire.await_lines(next.after)?;
            self.current = next.line;
        }
        Ok(&self.current)
    }

    fn consume(&mut self, count: usize) {
        let taken = count.min(self.current.len());
        self.current.drain(..taken);
    }
}

/// What one reply must be: its id and how it ended.
#[derive(Debug, PartialEq, Eq)]
struct Owed {
    /// The request id.
    id: String,
    /// `ok`, a tool error code or a JSON-RPC error code.
    ended: String,
}

/// The id and ending of one written line; `None` for a line with no id.
fn read_line(line: &str) -> io::Result<Option<Owed>> {
    let frame: Value = json::from_str(line).map_err(io::Error::other)?;
    let Some(id) = frame.get("id").map(Value::to_string) else {
        return Ok(None);
    };
    let protocol = frame
        .get("error")
        .and_then(|error| error.get("code"))
        .map(Value::to_string);
    let tool = frame
        .get("result")
        .and_then(|result| result.get("structuredContent"))
        .and_then(|content| content.get("error"))
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .map(String::from);
    let ended = match protocol.or(tool) {
        Some(code) => code,
        None => String::from("ok"),
    };
    Ok(Some(Owed { id, ended }))
}

/// The reply a request under `id` is owed.
fn owed(id: &str, ended: &str) -> Owed {
    Owed {
        id: Value::from(id).to_string(),
        ended: String::from(ended),
    }
}

/// One frame as the client sends it.
fn line(frame: &Value) -> Vec<u8> {
    wire::encode(frame, &Faults::operator(None))
}

/// One request line.
fn request(id: &str, method: &str, params: &Value) -> Vec<u8> {
    line(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
}

/// One task call under `id` whose acceptance command is `command`.
fn submit(id: &str, command: &str) -> Vec<u8> {
    let arguments = json!({"goal":"g","repo":"/origin","files":["README"],"acceptance":[command]});
    request(
        id,
        "tools/call",
        &json!({"name":"larry_submit_task","arguments":arguments}),
    )
}

/// The frames of one seed and the replies owed before end of input, in order.
#[derive(Default)]
struct Script {
    /// What the client sends.
    frames: Vec<Sent>,
    /// What the reader and the lockstep tasks answer, in frame order.
    replies: Vec<Owed>,
}

impl Script {
    /// Sends `line` once `after` lines were written.
    fn send(&mut self, line: Vec<u8>, after: usize) {
        self.frames.push(Sent { line, after });
    }

    /// Sends `line` once every earlier reply was written; it is owed one reply.
    fn lockstep(&mut self, line: Vec<u8>, id: &str, ended: &str) {
        self.send(line, self.replies.len());
        self.replies.push(owed(id, ended));
    }
}

/// The script of one seed.
fn script(seed: u64) -> Script {
    let mut rng = Rng(seed);
    let mut script = Script::default();
    let hello = json!({"protocolVersion":"2025-11-25"});
    script.lockstep(request("init", "initialize", &hello), "init", "ok");
    script.send(submit("long", HOLDS), script.replies.len());

    // Lockstep: each frame waits for every earlier reply, the long task held.
    let reused = wire::INVALID_REQUEST.to_string();
    for index in 0..REQUESTS {
        let id = format!("a{index}");
        match rng.below(4) {
            0 => script.lockstep(request(&id, "ping", &json!({})), &id, "ok"),
            1 => script.lockstep(request(&id, "tools/list", &json!({})), &id, "ok"),
            2 => script.lockstep(submit(&id, "quick"), &id, "ok"),
            _ => script.lockstep(submit("long", "quick"), "long", &reused),
        }
    }
    let cancel = wire::notification("notifications/cancelled", json!({"requestId":"long"}));
    script.lockstep(line(&cancel), "long", "task_cancelled");

    // Burst: one hundred task calls at once, every one of them held.
    let start = script.replies.len();
    let mut held = 0_usize;
    for index in 0..REQUESTS {
        if rng.below(3) == 0 {
            let id = format!("p{index}");
            let method = match rng.below(2) {
                0 => "ping",
                _ => "tools/list",
            };
            script.send(request(&id, method, &json!({})), start);
            script.replies.push(owed(&id, "ok"));
        }
        let id = format!("b{index}");
        script.send(submit(&id, HOLDS), start);
        match held < MAX_HELD {
            true => held = held.saturating_add(1),
            false => script.replies.push(owed(&id, "task_overloaded")),
        }
    }
    script
}

/// The run behind each task: a held one ends only on its cancel. A cancel that
/// never reaches it ends the wait on the estate's clock, as a typed error the
/// assertions refuse.
fn run_task(task: &Task, clock: &Clock, watch: Watch<'_>) -> Value {
    if !task.acceptance().iter().flatten().any(|word| word == HOLDS) {
        return json!({"isError": false});
    }
    let begun = clock.now();
    while !(watch.cancelled)() {
        if clock.now().saturating_sub(begun) >= PATIENCE {
            return tools::tool_error("never_cancelled", "no cancel reached this run");
        }
        std::thread::yield_now();
    }
    tools::tool_error("task_cancelled", "cancelled")
}

/// One seed's run: what was written before end of input, in order, and the held
/// replies after it, sorted.
fn replay(seed: u64, executor: &Executor, clock: &Clock) -> io::Result<(Vec<String>, Vec<String>)> {
    let Script { frames, replies } = script(seed);
    let wire = Wire::default();
    let client = Client {
        frames: frames.into_iter(),
        current: Vec::new(),
        wire: &wire,
    };
    let runs = |task: &Task, _: &Settings, watch: Watch<'_>| run_task(task, clock, watch);
    serve_with(client, &wire, wire::MAX_FRAME_BYTES, executor, &runs)?;
    let written = String::from_utf8(locked(&wire.bytes).clone()).map_err(io::Error::other)?;
    let mut lines: Vec<String> = written.lines().map(String::from).collect();
    assert_eq!(
        lines.len(),
        replies.len().saturating_add(MAX_HELD),
        "seed {seed}: every request is answered exactly once"
    );
    let mut tail = lines.split_off(replies.len());
    for (position, (line, want)) in lines.iter().zip(&replies).enumerate() {
        assert_eq!(
            read_line(line)?.as_ref(),
            Some(want),
            "seed {seed}: reply {position} is out of frame order"
        );
    }
    for line in &tail {
        let ended = read_line(line)?.map(|reply| reply.ended);
        assert_eq!(
            ended.as_deref(),
            Some("task_cancelled"),
            "seed {seed}: end of input cancels each held task"
        );
    }
    tail.sort();
    Ok((lines, tail))
}

/// A task held on a runner delays no `ping`, `tools/list` or second task, one
/// hundred calls at once are held to the bound and refused past it, replies keep
/// frame order, and one seed writes one trace.
#[test]
fn sim_a_long_task_delays_no_reply_and_replies_keep_frame_order() -> TestResult {
    let state = sim_tree::scratch("mcp-reader")?;
    let directory = state.to_str().ok_or("a UTF-8 scratch")?.to_owned();
    let settings = Settings::from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(directory.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        _ => None,
    })?;
    let executor = Executor::Connected(Box::new(settings));
    let clock = larry_runtime::live_clock()?;
    for seed in 0..SEEDS {
        let first = replay(seed, &executor, &clock)?;
        let second = replay(seed, &executor, &clock)?;
        assert_eq!(first, second, "seed {seed}: one seed, one trace");
    }
    Ok(())
}
