//! Seeded adversarial simulations of `larry acp`'s refusals and faults (larry#735).
//!
//! Source: the Agent Client Protocol v1 (`session/new` takes an absolute directory and a server
//! list, `session/prompt` content blocks) and JSON-RPC 2.0 section 5 (-32600, -32602, -32603).
//! Requirement: every refusal is one typed reply that leaves the agent serving, a prompt the
//! model never saw ends as an error or a `refusal` that says why, and a torn input stream or a
//! log that cannot be written is returned to the host, never dropped (larry#343, larry#515).
//! The reference answers are written here, never read from the agent.

use std::collections::BTreeMap;
use std::hint::black_box;
use std::io::{self, BufRead, BufReader, Cursor, ErrorKind, Read, Write};
#[cfg(unix)]
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

use lgwks_std::json::{self, Map, Value, json};
use lgwks_std::seeded::Seeded;

#[cfg(windows)]
use std::net::TcpStream as Wire;
#[cfg(unix)]
use std::os::unix::net::UnixStream as Wire;

use super::super::permission::{DEFAULT_WAIT, Waiting};
use super::super::updates::Updates;
use super::super::{
    Agent, Book, MAX_SESSIONS, Torn as TornBook, clear_finished, locked, mark, prove, serve_bounded,
};
use super::{host, live, request_line, tmp};
#[cfg(unix)]
use crate::executor::sim_gateway::remote_settings;
use crate::executor::sim_tree::scratch;
use crate::executor::{Approval, ExecError, Observer, Settings};
use crate::faults::Faults;
use crate::json_at::At;
use crate::mcp::wire;
use crate::sim_error::SimError;

/// What every simulation and helper here returns.
type TestResult<Outcome = ()> = Result<Outcome, SimError>;

/// Seeds of the refusal sweep, each run twice.
#[cfg(unix)]
const SEEDS: u64 = 24;
/// Refused requests per seed.
#[cfg(unix)]
const STEPS: u64 = 24;
/// Seeds of the stream and log fault sweeps.
const FAULT_SEEDS: u64 = 128;
/// The tenant policy of every session here: a prompt is refused for its input, never for it.
#[cfg(unix)]
const POLICY: &str = "file.read,file.write,process.spawn,model.invoke,net.egress";
/// A model no case may dial.
#[cfg(unix)]
const NOWHERE: &str = "http://127.0.0.1:1/v1";
/// What the dead log says.
const GONE: &str = "the log is gone";

/// A remote door's settings under `root`, whose `work` directory is the one allowed root.
#[cfg(unix)]
fn settings(root: &Path, url: &str) -> TestResult<Result<Settings, ExecError>> {
    let state = root.join("state");
    let state = state
        .to_str()
        .ok_or(SimError::Missing("a UTF-8 state directory"))?;
    let work = root.join("work");
    std::fs::create_dir_all(&work)?;
    Ok(Ok(remote_settings(state, url, POLICY, &work)?))
}

/// An initialized agent over `book`.
fn agent<'run>(settings: &'run Result<Settings, ExecError>, book: &'run Book) -> Agent<'run> {
    Agent {
        settings,
        host: host(),
        book,
        initialized: true,
        opened: 0,
        requests: 0,
    }
}

/// One request; every line written for it: updates, then the reply.
fn ask(agent: &mut Agent<'_>, method: &str, params: &Value) -> TestResult<Vec<Value>> {
    let mut out = Vec::new();
    agent.handle(request_line(&json!(1), method, params).as_bytes(), &mut out)?;
    let mut lines = Vec::new();
    for line in String::from_utf8(out)?.lines() {
        lines.push(json::from_str(line)?);
    }
    Ok(lines)
}

/// Opens a session on `cwd` and returns its id.
#[cfg(unix)]
fn open(agent: &mut Agent<'_>, cwd: &Path) -> TestResult<String> {
    let params = json!({"cwd": cwd.to_string_lossy(), "mcpServers": []});
    let lines = ask(agent, "session/new", &params)?;
    lines
        .last()
        .and_then(|reply| reply.member("/result/sessionId")?.as_str())
        .map(str::to_owned)
        .ok_or(SimError::Missing("a session id"))
}

/// A prompt of one text block.
#[cfg(unix)]
fn text_prompt(session: &str, text: &str) -> Value {
    json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]})
}

/// The places and sessions a refused request is drawn over.
#[cfg(unix)]
struct Ground {
    /// A session inside the tenant's root.
    inside: String,
    /// A session outside it.
    outside: String,
    /// A session whose directory was removed.
    gone: String,
    /// The tenant's root.
    work: String,
    /// A file, never a directory.
    file: String,
}

/// A refused request: method, params, error code, message (`None`: the owner words it).
#[cfg(unix)]
type Draw = (&'static str, Value, i64, Option<String>);

/// One refused request with the answer the protocol owes it.
#[cfg(unix)]
fn draw(rng: &mut Seeded, ground: &Ground) -> TestResult<Draw> {
    let invalid = wire::INVALID_PARAMS;
    let new = |params: Value, message: &str| {
        ("session/new", params, invalid, Some(String::from(message)))
    };
    let prompt = |session: &str, text: &str, message: String| {
        (
            "session/prompt",
            text_prompt(session, text),
            invalid,
            Some(message),
        )
    };
    let not_text = [
        json!({}),
        json!({"sessionId": 4}),
        json!({"sessionId": null}),
    ];
    let pick = not_text
        .get(rng.index(not_text.len())?)
        .ok_or(SimError::Missing("a session id draw"))?
        .clone();
    let unnamed = |method: &'static str, params: Value| {
        (
            method,
            params,
            invalid,
            Some(String::from("sessionId must be a string")),
        )
    };
    Ok(match rng.below(12)? {
        0 => new(json!({"cwd": 7, "mcpServers": []}), "cwd must be a string"),
        1 => new(
            json!({"cwd": ground.file, "mcpServers": []}),
            "cwd is not a directory",
        ),
        2 => new(
            json!({"cwd": "work", "mcpServers": []}),
            "cwd must be an absolute path",
        ),
        3 => new(
            json!({"cwd": ground.work, "mcpServers": {}}),
            "mcpServers must be an array",
        ),
        4 => unnamed("session/prompt", pick),
        5 => unnamed("session/close", pick),
        6 => prompt("larry-0-99", "x", String::from("unknown session")),
        7 => {
            let blank = " \n\t".repeat(rng.index(8)?);
            prompt(
                &ground.inside,
                &blank,
                String::from("the instruction is empty"),
            )
        }
        8 => prompt(
            &ground.inside,
            "a\0b",
            String::from("the instruction holds a NUL byte"),
        ),
        9 => {
            let len = rng.index(64)?.saturating_add(65_537);
            let message = format!("the instruction is {len} bytes, over 65536");
            prompt(&ground.inside, &"x".repeat(len), message)
        }
        10 => prompt(
            &ground.gone,
            "do it",
            String::from("the working directory is not a directory"),
        ),
        _ => (
            "session/prompt",
            text_prompt(&ground.outside, "do it"),
            wire::INTERNAL_ERROR,
            None,
        ),
    })
}

/// One seed's refused requests on one agent; every line it wrote.
#[cfg(unix)]
fn refusals(
    seed: u64,
    root: &Path,
    settings: &Result<Settings, ExecError>,
) -> TestResult<Vec<Value>> {
    let mut rng = Seeded::from_seed(seed.wrapping_add(21 << 40));
    let book: Book = Mutex::new(BTreeMap::new());
    let mut agent = agent(settings, &book);
    let (work, outside, gone) = (root.join("work"), root.join("outside"), root.join("gone"));
    let file = root.join("file");
    std::fs::create_dir_all(&outside)?;
    std::fs::create_dir_all(&gone)?;
    std::fs::write(&file, "not a directory")?;
    let ground = Ground {
        inside: open(&mut agent, &work)?,
        outside: open(&mut agent, &outside)?,
        gone: open(&mut agent, &gone)?,
        work: work.to_string_lossy().into_owned(),
        file: file.to_string_lossy().into_owned(),
    };
    std::fs::remove_dir(&gone)?;
    let mut written = Vec::new();
    for step in 0..STEPS {
        let (method, params, code, message) = draw(&mut rng, &ground)?;
        let lines = ask(&mut agent, method, &params)?;
        let context = format!("seed {seed} step {step} {method}");
        assert_eq!(lines.len(), 1, "{context}: one reply, no update {lines:?}");
        let reply = lines.first().ok_or(SimError::Missing("a reply"))?;
        assert_eq!(
            reply.member("/error/code"),
            Some(&json!(code)),
            "{context}: {reply}"
        );
        if let Some(message) = message {
            assert_eq!(
                reply.member("/error/message"),
                Some(&json!(message)),
                "{context}"
            );
        }
        written.extend(lines);
    }
    let closed = ask(
        &mut agent,
        "session/close",
        &json!({"sessionId": ground.inside}),
    )?;
    let closed = closed.last().ok_or(SimError::Missing("a close reply"))?;
    assert_eq!(
        closed.member("/result"),
        Some(&json!({})),
        "seed {seed}: the agent still serves"
    );
    Ok(written)
}

#[cfg(unix)]
#[test]
fn sim_acp_every_session_refusal_matches_the_reference_for_every_seed() -> TestResult {
    let root = scratch("acp-refusals")?;
    let settings = settings(&root, NOWHERE)?;
    for seed in 0..SEEDS {
        let first = refusals(seed, &root, &settings)?;
        let second = refusals(seed, &root, &settings)?;
        assert_eq!(first, second, "seed {seed}: one seed, one trace");
        assert!(
            !root.join("work/made.txt").exists(),
            "seed {seed}: nothing ran"
        );
    }
    Ok(())
}

/// A prompt answered with one message to the person and then the reply, on an agent that
/// still serves afterwards.
#[cfg(unix)]
fn told(settings: &Result<Settings, ExecError>, work: &Path) -> TestResult<(String, Value)> {
    let book: Book = Mutex::new(BTreeMap::new());
    let mut agent = agent(settings, &book);
    let session = open(&mut agent, work)?;
    let lines = ask(
        &mut agent,
        "session/prompt",
        &text_prompt(&session, "do it"),
    )?;
    assert_eq!(lines.len(), 2, "one update and one reply: {lines:?}");
    let [ref update, ref reply] = *lines.as_slice() else {
        return Err(SimError::Missing("one update and one reply"));
    };
    assert_eq!(
        update.member("/params/update/sessionUpdate"),
        Some(&json!("agent_message_chunk")),
        "{update}"
    );
    let said = update
        .member("/params/update/content/text")
        .and_then(Value::as_str)
        .ok_or(SimError::Missing("the message text"))?
        .to_owned();
    let again = ask(&mut agent, "session/close", &json!({"sessionId": session}))?;
    assert_eq!(again.len(), 1, "the agent still serves: {again:?}");
    Ok((said, reply.clone()))
}

/// Requirement: a prompt whose tenant policy cannot be read, or whose route is refused, ends
/// saying why and never reaches a model.
#[cfg(unix)]
#[test]
fn sim_acp_a_lost_ledger_or_refused_route_ends_the_prompt_saying_why() -> TestResult {
    for damage in ["a directory", "not a database"] {
        let root = scratch("acp-ledger")?;
        let settings = settings(&root, NOWHERE)?;
        for name in ["executor.db", "executor.db-wal", "executor.db-shm"] {
            match std::fs::remove_file(root.join("state").join(name)) {
                Ok(()) => {}
                Err(cause) if cause.kind() == ErrorKind::NotFound => {}
                Err(cause) => return Err(cause.into()),
            }
        }
        let database = root.join("state/executor.db");
        match damage {
            "a directory" => std::fs::create_dir(&database)?,
            _ => std::fs::write(&database, [0x5a_u8; 4096])?,
        }
        let (said, reply) = told(&settings, &root.join("work"))?;
        assert_eq!(
            reply.member("/error/code"),
            Some(&json!(wire::INTERNAL_ERROR)),
            "{damage}: {reply}"
        );
        assert_eq!(
            reply.member("/error/message"),
            Some(&json!(said)),
            "{damage}: the person is told the same"
        );
    }
    // A provisioned tenant with no route at all: refused before a byte is sent.
    let root = scratch("acp-route")?;
    let settings = unrouted(&root)?;
    let (said, reply) = told(&settings, &root.join("work"))?;
    assert_eq!(
        reply.member("/result/stopReason"),
        Some(&json!("refusal")),
        "{reply}"
    );
    assert!(
        said.contains("route"),
        "the refusal names the route: {said}"
    );
    Ok(())
}

/// A provisioned tenant under `root` whose environment names no model: no route resolves.
#[cfg(unix)]
fn unrouted(root: &Path) -> TestResult<Result<Settings, ExecError>> {
    // Provisions the state directory and its allowed root.
    let routed = settings(root, NOWHERE)?;
    drop(routed);
    let state = root.join("state").to_string_lossy().into_owned();
    let key = crate::executor::sim_tree::key_file(root.join("state").as_path())?
        .display()
        .to_string();
    Ok(Ok(Settings::remote_from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        "LARRY_POLICY" => Some(String::from(POLICY)),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        _ => None,
    })?))
}

/// A log nobody reads: every write fails.
struct DeadLog;

impl Write for DeadLog {
    fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
        Err(io::Error::other(GONE))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// An input stream that is reset after its bytes and never reaches end of input.
struct Torn(Cursor<Vec<u8>>);

impl Read for Torn {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = self.fill_buf()?.read(out)?;
        self.consume(count);
        Ok(count)
    }
}

impl BufRead for Torn {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let end = u64::try_from(self.0.get_ref().len()).map_err(io::Error::other)?;
        if self.0.position() >= end {
            return Err(io::Error::new(ErrorKind::ConnectionReset, "torn"));
        }
        self.0.fill_buf()
    }

    fn consume(&mut self, count: usize) {
        self.0.consume(count);
    }
}

#[test]
fn sim_acp_a_torn_input_stream_is_returned_after_every_whole_frame_is_answered() -> TestResult {
    let settings = Err(ExecError::StateDirUnset);
    for seed in 0..FAULT_SEEDS {
        let mut rng = Seeded::from_seed(seed.wrapping_add(22 << 40));
        let whole = rng.below(12)?;
        let mut input = Vec::new();
        for index in 0..whole {
            input.extend(request_line(&json!(index), "initialize", &json!({})).into_bytes());
            input.push(b'\n');
        }
        let cut = request_line(&json!(whole), "initialize", &json!({}));
        input.extend(cut.bytes().take(rng.index(cut.len())?));
        let mut out = Vec::new();
        let ended = serve_bounded(
            Torn(Cursor::new(input)),
            &mut out,
            wire::MAX_FRAME_BYTES,
            &settings,
            host(),
            io::sink(),
        );
        assert_eq!(
            ended.map_err(|cause| cause.kind()),
            Err(ErrorKind::ConnectionReset),
            "seed {seed}"
        );
        let answered = u64::try_from(String::from_utf8(out)?.lines().count())?;
        assert_eq!(answered, whole, "seed {seed}: one reply per whole frame");
    }
    Ok(())
}

/// Requirement: a line the operator never got is a fault of the call that wrote it.
#[test]
fn sim_acp_a_log_that_cannot_be_written_is_returned_never_dropped() -> TestResult {
    let gone = Err::<(), _>(String::from(GONE));

    // The container proof, read or not, is said on the log.
    let docker = scratch("acp-prove-docker")?;
    std::fs::write(docker.join(".dockerenv"), "")?;
    let broken = scratch("acp-prove-broken")?;
    std::fs::write(broken.join("run"), "a file where a directory belongs")?;
    let empty = scratch("acp-prove-empty")?;
    for root in [&docker, &broken, &empty] {
        assert_eq!(
            prove(root, &mut DeadLog)
                .map(drop)
                .map_err(|cause| cause.to_string()),
            gone,
            "{}",
            root.display()
        );
    }

    // An answer that finds its wait over is logged; the frame is spent either way.
    for seed in 0..FAULT_SEEDS {
        let request = format!("larry-permission-{seed}");
        let late = json!({"jsonrpc": "2.0", "id": request, "result": {}}).to_string();
        let waits = || -> Book {
            let (answer, _) = sync_channel(1);
            let mut entry = live("/");
            entry.waiting = Some(Waiting {
                request: request.clone(),
                prompt_no: 1,
                answer,
            });
            Mutex::new(BTreeMap::from([(String::from("only"), entry)]))
        };
        let book = waits();
        let mut log = Vec::new();
        assert!(
            mark(late.as_bytes(), &book, &mut log)?,
            "seed {seed}: the answer is spent"
        );
        let said = String::from_utf8(log)?;
        assert!(
            said.starts_with(&format!(
                "larry acp: an answer to {request} found its wait over"
            )),
            "seed {seed}: {said}"
        );
        assert_eq!(
            mark(late.as_bytes(), &waits(), &mut DeadLog).map_err(|cause| cause.to_string()),
            Err(String::from(GONE)),
            "seed {seed}"
        );
        clear_finished(&book, "never-opened", seed);
        assert_eq!(
            locked(&book)?.len(),
            1,
            "seed {seed}: an unknown session changes nothing"
        );
    }
    cancel_with_a_dead_log()
}

/// Two ends of one connection, one for the client and one for the agent.
#[cfg(unix)]
fn wire_pair() -> io::Result<(Wire, Wire)> {
    Wire::pair()
}

/// Two ends of one loopback connection, one for the client and one for the agent.
#[cfg(windows)]
fn wire_pair() -> io::Result<(Wire, Wire)> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let near = Wire::connect(listener.local_addr()?)?;
    Ok((near, listener.accept()?.0))
}

/// One reply line from the agent.
fn reply_from(client: &mut BufReader<Wire>) -> TestResult<Value> {
    let mut line = String::new();
    client.read_line(&mut line)?;
    Ok(json::from_str(&line)?)
}

/// A whole agent whose log is dead: the cancel is read, and its lost acknowledgement is what
/// serving returns once the client leaves (larry#343).
fn cancel_with_a_dead_log() -> TestResult {
    let (near, far) = wire_pair()?;
    let cwd = tmp()?;
    let settings = Err(ExecError::StateDirUnset);
    std::thread::scope(|scope| {
        let settings = &settings;
        let agent = scope.spawn(move || -> io::Result<()> {
            serve_bounded(
                BufReader::new(far.try_clone()?),
                far,
                wire::MAX_FRAME_BYTES,
                settings,
                host(),
                DeadLog,
            )
        });
        let mut sender = near.try_clone()?;
        let mut client = BufReader::new(near);
        let hello = request_line(&json!(1), "initialize", &json!({"protocolVersion": 1}));
        writeln!(sender, "{hello}")?;
        let first = reply_from(&mut client)?;
        assert!(first.member("/result").is_some(), "{first}");
        let new = json!({"cwd": cwd, "mcpServers": []});
        writeln!(sender, "{}", request_line(&json!(2), "session/new", &new))?;
        let second = reply_from(&mut client)?;
        let session = second
            .member("/result/sessionId")
            .and_then(Value::as_str)
            .ok_or(SimError::Missing("a session id"))?;
        let cancel = json!({"jsonrpc": "2.0", "method": "session/cancel",
            "params": {"sessionId": session}});
        writeln!(sender, "{cancel}")?;
        sender.shutdown(std::net::Shutdown::Write)?;
        // A panicked agent fails the comparison below with its own message.
        let served = match agent.join() {
            Ok(served) => served,
            Err(payload) => Err(io::Error::other(crate::panic_text(payload.as_ref()))),
        };
        assert_eq!(
            served.map_err(|cause| cause.to_string()),
            Err(String::from(GONE)),
            "the lost acknowledgement is returned"
        );
        Ok(())
    })
}

/// Every session `book` holds when a holder dies with it locked, read past the poison.
fn torn_entries(book: &Book) -> TestResult<Vec<(bool, bool)>> {
    match book.lock() {
        Ok(_) => Err(SimError::Missing("a poisoned book")),
        Err(poisoned) => Ok(poisoned
            .into_inner()
            .values()
            .map(|entry| (entry.abandoned, entry.waiting.is_none()))
            .collect()),
    }
}

/// A book of `size` sessions, each with a prompt waiting on a permission ask, whose holder
/// then panicked with it locked; and the receiving end of each wait.
fn poisoned(cwd: &str, size: usize) -> (Book, Vec<Receiver<Map>>) {
    let mut entries = BTreeMap::new();
    let mut answers = Vec::new();
    for n in 0..size {
        let (answer, answered) = sync_channel(1);
        let mut entry = live(cwd);
        entry.prompts = 1;
        entry.waiting = Some(Waiting {
            request: format!("larry-permission-{n}"),
            prompt_no: 1,
            answer,
        });
        entries.insert(format!("s{n}"), entry);
        answers.push(answered);
    }
    let book: Book = Mutex::new(entries);
    std::thread::scope(|scope| {
        let crashed = scope
            .spawn(|| {
                let held = book.lock();
                assert!(
                    black_box(false),
                    "size {size}: dies holding {}",
                    held.is_ok()
                );
            })
            .join();
        assert!(crashed.is_err(), "size {size}: the holder panicked");
    });
    (book, answers)
}

/// Requirement: a holder that panics with the session book locked may leave a waiter, a cancel
/// or a slot half written, so the book fails closed (larry#960): every session stops, every
/// permission wait is dropped, and every new session, prompt, close, cancel and answer is
/// refused, for every book size up to the bound. Source: `std::sync::Mutex` poisoning, which
/// marks a lock whose holder panicked. Catches a lock that recovers the map with `into_inner`.
#[test]
fn sim_acp_a_poisoned_book_stops_every_session_and_refuses_each_change() -> TestResult {
    let settings = Err(ExecError::StateDirUnset);
    let cwd = tmp()?;
    let refusal = TornBook {}.to_string();
    for size in 1..=MAX_SESSIONS {
        let (book, answers) = poisoned(&cwd, size);
        assert!(
            matches!(locked(&book), Err(TornBook {})),
            "size {size}: refused"
        );
        for (n, answered) in answers.iter().enumerate() {
            assert_eq!(
                answered.try_recv(),
                Err(TryRecvError::Disconnected),
                "size {size}: wait {n} is dropped"
            );
        }
        assert_eq!(
            torn_entries(&book)?,
            vec![(true, true); size],
            "size {size}: every session stopped"
        );

        let mut log = Vec::new();
        let cancel = json!({"jsonrpc": "2.0", "method": "session/cancel",
            "params": {"sessionId": "s0"}});
        let late = json!({"jsonrpc": "2.0", "id": "larry-permission-0", "result": {}});
        for frame in [cancel, late] {
            assert!(
                !mark(frame.to_string().as_bytes(), &book, &mut log)?,
                "size {size}: {frame} goes on to the agent"
            );
        }
        assert_eq!(
            String::from_utf8(log)?,
            format!("larry acp: {refusal}\n").repeat(2),
            "size {size}: the reader logs the tear"
        );

        let mut agent = agent(&settings, &book);
        let prompt = json!({"sessionId": "s0", "prompt": [{"type": "text", "text": "ls"}]});
        for (method, params) in [
            ("session/new", json!({"cwd": cwd, "mcpServers": []})),
            ("session/prompt", prompt),
            ("session/close", json!({"sessionId": "s0"})),
        ] {
            let lines = ask(&mut agent, method, &params)?;
            let [ref reply] = *lines.as_slice() else {
                return Err(SimError::Missing("one reply"));
            };
            assert_eq!(
                reply.member("/error/code").and_then(Value::as_i64),
                Some(-32603),
                "size {size}: {method} is refused: {reply}"
            );
            assert_eq!(
                reply.member("/error/message").and_then(Value::as_str),
                Some(refusal.as_str()),
                "size {size}: {method} names the tear"
            );
        }

        let (mut out, mut requests) = (Vec::new(), 0);
        let faults = Faults::operator(None);
        let mut updates = Updates::new(
            &mut out,
            "s0",
            &book,
            1,
            DEFAULT_WAIT,
            &mut requests,
            faults,
        );
        assert!(updates.cancelled(), "size {size}: the prompt stops");
        assert!(
            matches!(updates.permit_step(0, "ls"), Approval::Decline),
            "size {size}: nothing is asked"
        );
        drop(updates);
        assert!(out.is_empty(), "size {size}: nothing is written");
        assert_eq!(requests, 0, "size {size}: no permission request is sent");
        assert_eq!(
            torn_entries(&book)?.len(),
            size,
            "size {size}: no slot moved"
        );
    }
    Ok(())
}
