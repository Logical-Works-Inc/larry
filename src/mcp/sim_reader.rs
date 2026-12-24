//! One hundred concurrent requests through the real reader, runners and writer,
//! one task of which never ends on its own (larry#506).
//!
//! Source: MCP 2025-11-25 (stdio, Cancellation) and CWE-400 (uncontrolled
//! resource consumption). One seed drives the mix of `ping`, `tools/list`, task
//! calls and reused ids. The client sends the next frame of the first half only
//! once every line it is owed was written, so a held task that delayed any reply
//! would stop the client; the second half sends one hundred task calls at once.

use std::error::Error;
use std::io::{self, Write};
#[cfg(unix)]
use std::io::{BufRead, Read};
use std::sync::{Condvar, Mutex};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::json::{self, Value, json};

#[cfg(unix)]
use super::super::super::tools;
use super::super::super::tools::Executor;
use super::super::super::{modern, serve_with, wire};
#[cfg(unix)]
use super::super::MAX_HELD;
use super::super::locked;
use super::rng::Rng;
#[cfg(unix)]
use crate::executor::sim_tree;
use crate::executor::{Settings, Task, Watch};
use crate::faults::Faults;

/// What the simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Seeds the sweep runs, each twice.
#[cfg(unix)]
const SEEDS: u64 = 32;
/// Requests of each half.
#[cfg(unix)]
const REQUESTS: usize = 100;
/// The bound on a wait that only a broken server reaches; it decides no pass.
#[cfg(unix)]
const PATIENCE: Duration = Duration::from_secs(30);
/// The acceptance command that marks a task which ends only on its cancel.
#[cfg(unix)]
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
    #[cfg(unix)]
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
#[cfg(unix)]
struct Sent {
    /// The line, newline included.
    line: Vec<u8>,
    /// Lines that must be written first.
    after: usize,
}

/// A client that holds each frame back until its lines are written.
#[cfg(unix)]
struct Client<'wire> {
    /// The frames still to send.
    frames: std::vec::IntoIter<Sent>,
    /// What is left of the frame being read.
    current: Vec<u8>,
    /// Where the replies appear.
    wire: &'wire Wire,
}

#[cfg(unix)]
impl Read for Client<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = self.fill_buf()?.read(out)?;
        self.consume(count);
        Ok(count)
    }
}

#[cfg(unix)]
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
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct Owed {
    /// The request id.
    id: String,
    /// `ok`, a tool error code or a JSON-RPC error code.
    ended: String,
}

/// The id and ending of one written line; `None` for a line with no id.
#[cfg(unix)]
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
#[cfg(unix)]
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
#[cfg(unix)]
fn submit(id: &str, command: &str) -> Vec<u8> {
    let arguments = json!({"goal":"g","repo":"/origin","files":["README"],"acceptance":[command]});
    request(
        id,
        "tools/call",
        &json!({"name":"larry_submit_task","arguments":arguments}),
    )
}

/// The frames of one seed and the replies owed before end of input, in order.
#[cfg(unix)]
#[derive(Default)]
struct Script {
    /// What the client sends.
    frames: Vec<Sent>,
    /// What the reader and the lockstep tasks answer, in frame order.
    replies: Vec<Owed>,
}

#[cfg(unix)]
impl Script {
    /// Sends `line` once `after` lines were written.
    #[cfg(unix)]
    fn send(&mut self, line: Vec<u8>, after: usize) {
        self.frames.push(Sent { line, after });
    }

    /// Sends `line` once every earlier reply was written; it is owed one reply.
    #[cfg(unix)]
    fn lockstep(&mut self, line: Vec<u8>, id: &str, ended: &str) {
        self.send(line, self.replies.len());
        self.replies.push(owed(id, ended));
    }
}

/// The script of one seed.
#[cfg(unix)]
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
#[cfg(unix)]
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
#[cfg(unix)]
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

/// Seeds the stateless sweep runs, each twice.
const STATELESS_SEEDS: u64 = 400;
/// Frames of one stateless seed, before its truncated last one.
const STATELESS_FRAMES: u32 = 60;
/// The `_meta` keys of a 2026-07-28 request (Basic, per-request fields).
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const CLIENT: &str = "io.modelcontextprotocol/clientInfo";
const LEVEL: &str = "io.modelcontextprotocol/logLevel";

/// What one generated frame must draw, as the specification words it.
#[derive(Debug)]
enum Verdict {
    /// A cacheable result: `server/discover` or `tools/list`.
    Complete,
    /// The empty `ping` result of a client that has not initialized.
    Pong,
    /// A JSON-RPC error with this code and message.
    Refused(i64, &'static str),
    /// -32022 echoing the version asked for.
    Unsupported(String),
}

/// An index below `bound`, by the seed.
fn index_below(rng: &mut Rng, bound: usize) -> io::Result<usize> {
    let bound = u32::try_from(bound).map_err(io::Error::other)?;
    rng.index(bound).map_err(io::Error::other)
}

/// One of `pool`, by the seed.
fn one_of<T: Clone>(rng: &mut Rng, pool: &[T]) -> io::Result<T> {
    let at = index_below(rng, pool.len())?;
    pool.get(at)
        .cloned()
        .ok_or_else(|| io::Error::other("a pick outside its pool"))
}

/// A `_meta` object, each member present, absent or hostile by the seed.
fn hostile_meta(rng: &mut Rng) -> io::Result<Value> {
    let versions = [
        Some(json!("2026-07-28")),
        Some(json!("2026-07-28")),
        Some(json!("2026-07-28")),
        Some(json!("2025-11-25")),
        Some(json!("")),
        Some(json!(20_260_728)),
        Some(Value::Null),
        Some(json!(["2026-07-28"])),
        None,
    ];
    let capabilities = [
        Some(json!({})),
        Some(json!({})),
        Some(json!({"roots": {}})),
        Some(json!([])),
        Some(json!("all")),
        Some(Value::Null),
        None,
    ];
    let clients = [
        None,
        None,
        Some(json!({"name": "c", "version": "1"})),
        Some(json!({"name": "c"})),
        Some(json!({"version": "1"})),
        Some(json!({"name": 1, "version": "1"})),
        Some(json!({"name": "c", "version": 2})),
        Some(json!("client")),
    ];
    let levels = [
        None,
        None,
        Some(json!("debug")),
        Some(json!("emergency")),
        Some(json!("LOUD")),
        Some(json!("")),
        Some(json!(3)),
        Some(Value::Null),
    ];
    let mut meta = json::Map::new();
    for (key, pool) in [
        (VERSION, versions.as_slice()),
        (CAPABILITIES, capabilities.as_slice()),
        (CLIENT, clients.as_slice()),
        (LEVEL, levels.as_slice()),
    ] {
        if let Some(value) = one_of(rng, pool)? {
            meta.insert(String::from(key), value);
        }
    }
    Ok(Value::Object(meta))
}

/// The reference: version, then method, then the rest of `_meta`, in the order
/// the 2026-07-28 specification judges them. A request with no version in
/// `_meta` reaches no initialized session here.
fn reference(method: &str, params: Option<&Value>) -> Verdict {
    let served = ["server/discover", "tools/list", "tools/call"];
    let unknown = Verdict::Refused(wire::METHOD_NOT_FOUND, "method not found");
    let invalid = |message| Verdict::Refused(wire::INVALID_PARAMS, message);
    let meta = params.and_then(|found| found.get("_meta"));
    let Some((meta, version)) =
        meta.and_then(|found| found.get(VERSION).map(|version| (found, version)))
    else {
        return match method {
            "ping" => Verdict::Pong,
            _ if served.contains(&method) => invalid(
                "params._meta must carry io.modelcontextprotocol/protocolVersion and io.modelcontextprotocol/clientCapabilities; legacy clients send initialize first",
            ),
            _ => unknown,
        };
    };
    let Some(version) = version.as_str() else {
        return invalid("io.modelcontextprotocol/protocolVersion must be a string");
    };
    if version != "2026-07-28" {
        return Verdict::Unsupported(String::from(version));
    }
    if !served.contains(&method) {
        return unknown;
    }
    if !meta
        .get(CAPABILITIES)
        .is_some_and(|found| found.as_object().is_some())
    {
        return invalid(
            "io.modelcontextprotocol/clientCapabilities is required and must be an object",
        );
    }
    if let Some(client) = meta.get(CLIENT) {
        let text = |key: &str| client.get(key).and_then(Value::as_str).is_some();
        if !text("name") || !text("version") {
            return invalid("io.modelcontextprotocol/clientInfo needs a string name and version");
        }
    }
    let known = [
        "debug",
        "info",
        "notice",
        "warning",
        "error",
        "critical",
        "alert",
        "emergency",
    ];
    if let Some(level) = meta.get(LEVEL)
        && !level.as_str().is_some_and(|found| known.contains(&found))
    {
        return invalid("io.modelcontextprotocol/logLevel is not a recognized log level");
    }
    match method {
        "tools/call" => invalid("unknown tool"),
        _ => Verdict::Complete,
    }
}

/// Holds one written reply against what the reference owes request `id`.
fn assert_verdict(reply: &Value, id: u32, want: &Verdict, seed: u64) {
    let context = format!("seed {seed} frame {id}");
    assert_eq!(reply.get("id"), Some(&json!(id)), "{context}: {reply}");
    let result = reply.get("result");
    let member = |key: &str| result.and_then(|found| found.get(key));
    let error = |key: &str| reply.get("error").and_then(|found| found.get(key));
    let code = error("code").and_then(Value::as_i64);
    match *want {
        Verdict::Complete => {
            assert_eq!(
                member("resultType"),
                Some(&json!("complete")),
                "{context}: {reply}"
            );
            let server = member("_meta")
                .and_then(|meta| meta.get("io.modelcontextprotocol/serverInfo"))
                .and_then(|info| info.get("name"));
            assert_eq!(server, Some(&json!("larry")), "{context}: {reply}");
            assert_eq!(member("ttlMs"), Some(&json!(3_600_000)), "{context}: ttl");
            assert_eq!(member("cacheScope"), Some(&json!("public")), "{context}");
        }
        Verdict::Pong => assert_eq!(result, Some(&json!({})), "{context}: {reply}"),
        Verdict::Refused(want_code, message) => {
            assert_eq!(code, Some(want_code), "{context}: {reply}");
            assert_eq!(error("message"), Some(&json!(message)), "{context}");
        }
        Verdict::Unsupported(ref asked) => {
            let unsupported = Some(wire::UNSUPPORTED_PROTOCOL_VERSION);
            assert_eq!(code, unsupported, "{context}: {reply}");
            let echoed = error("data").and_then(|data| data.get("requested"));
            assert_eq!(echoed, Some(&json!(asked)), "{context}: requested");
        }
    }
}

/// One seed's hostile stateless session through the real reader: every reply is
/// checked against the reference, and the last frame is cut mid-bytes.
fn stateless_replay(seed: u64, executor: &Executor) -> io::Result<Vec<u8>> {
    let mut rng = Rng(seed);
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    let methods = [
        "server/discover",
        "tools/list",
        "tools/call",
        "ping",
        "logging/setLevel",
    ];
    for id in 0..STATELESS_FRAMES {
        let method = one_of(&mut rng, &methods)?;
        // Only `tools/call` reads `name`; this one names no tool, so nothing runs.
        let params = match rng.below(8) {
            0 => None,
            1 => Some(json!({"name": "nope"})),
            2 => Some(json!({"name": "nope", "_meta": "not an object"})),
            _ => Some(json!({"name": "nope", "_meta": hostile_meta(&mut rng)?})),
        };
        let versioned = params
            .as_ref()
            .and_then(|found| found.get("_meta"))
            .is_some_and(|meta| meta.get(VERSION).is_some());
        let routed = modern::stateless_meta(params.as_ref().and_then(Value::as_object));
        assert_eq!(
            routed.is_some(),
            versioned,
            "seed {seed} frame {id}: the era follows the version key alone"
        );
        wanted.push(reference(method, params.as_ref()));
        let mut frame = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if let (Some(members), Some(params)) = (frame.as_object_mut(), params) {
            members.insert("params", params);
        }
        input.extend(line(&frame));
    }
    // A client that dies mid-frame: no proper prefix of a request is JSON.
    let whole = request(
        "cut",
        "tools/list",
        &json!({"_meta": hostile_meta(&mut rng)?}),
    );
    let keep = index_below(&mut rng, whole.len().saturating_sub(2))?.saturating_add(1);
    input.extend(whole.iter().take(keep));

    let wire = Wire::default();
    let runs = |_: &Task, _: &Settings, _: Watch<'_>| json!({"isError": false});
    serve_with(
        io::Cursor::new(input),
        &wire,
        wire::MAX_FRAME_BYTES,
        executor,
        &runs,
    )?;
    let written = locked(&wire.bytes).clone();
    let replies = std::str::from_utf8(&written)
        .map_err(io::Error::other)?
        .lines()
        .map(json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    assert_eq!(
        replies.len(),
        wanted.len().saturating_add(1),
        "seed {seed}: one reply per frame, the cut one included"
    );
    for ((id, want), reply) in (0..STATELESS_FRAMES).zip(&wanted).zip(&replies) {
        assert_verdict(reply, id, want, seed);
    }
    let cut = replies
        .last()
        .ok_or_else(|| io::Error::other("no reply to the cut frame"))?;
    // An unknown id is omitted, never null (`JSONRPCErrorResponse`, schema.json).
    assert_eq!(cut.get("id"), None, "seed {seed}: {cut}");
    assert_eq!(
        cut.get("error").and_then(|error| error.get("code")),
        Some(&json!(wire::PARSE_ERROR)),
        "seed {seed}: a cut frame is a parse error: {cut}"
    );
    Ok(written)
}

/// Source: MCP 2026-07-28 Basic and Versioning. Every hostile `_meta`, method and
/// cut frame gets the reply the reference owes, in order, with no handshake, and
/// one seed writes one trace.
#[test]
fn sim_every_stateless_frame_gets_the_reference_verdict_for_every_seed() -> TestResult {
    let executor = Executor::Absent(crate::executor::ExecError::StateDirUnset);
    for seed in 0..STATELESS_SEEDS {
        let first = stateless_replay(seed, &executor)?;
        let second = stateless_replay(seed, &executor)?;
        assert_eq!(first, second, "seed {seed}: one seed, one trace");
    }
    Ok(())
}

/// A task held on a runner delays no `ping`, `tools/list` or second task, one
/// hundred calls at once are held to the bound and refused past it, replies keep
/// frame order, and one seed writes one trace.
#[cfg(unix)]
#[test]
fn sim_a_long_task_delays_no_reply_and_replies_keep_frame_order() -> TestResult {
    let state = sim_tree::scratch("mcp-reader")?;
    let directory = state.to_str().ok_or("a UTF-8 scratch")?.to_owned();
    let key = sim_tree::key_file(&state)?.display().to_string();
    let settings = Settings::from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(directory.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        _ => None,
    })?;
    let executor = Executor::Connected(Box::new(settings));
    let clock = crate::runtime::live_clock()?;
    for seed in 0..SEEDS {
        let first = replay(seed, &executor, &clock)?;
        let second = replay(seed, &executor, &clock)?;
        assert_eq!(first, second, "seed {seed}: one seed, one trace");
    }
    Ok(())
}
