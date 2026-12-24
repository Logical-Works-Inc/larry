//! Simulations of the MCP listing (larry#685). Source: MCP 2025-11-25, Lifecycle and stdio
//! transport (a client bounds every request; one message a line), MCP 2026-07-28 (stateless
//! requests), CWE-400 and CWE-835 (a peer that never ends a message or a loop).
//! Requirement: whatever a server says, in whatever pieces, the listing ends within its bound
//! with its tools or a typed reason, and what is written to it stays under one pipe.

use std::cell::Cell;
use std::io::{self, Read, Write};
use std::sync::atomic::AtomicBool;
#[cfg(unix)]
use std::sync::atomic::Ordering;
use std::time::Duration;

use lgwks_deps::storefront::rusqlite;
#[cfg(unix)]
use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_macros::Error;
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;

#[cfg(unix)]
use super::listing;
use super::{
    BOUND, Bounded, Down, MAX_CURSOR_BYTES, MAX_FRAMES, MAX_NAME_CHARS, MAX_PAGES, MAX_TOOLS,
    Tools, row, tools,
};
use crate::executor::ExecError;
use crate::executor::mcp_servers::ServerError;
#[cfg(unix)]
use crate::executor::mcp_servers::{NONE_ADDED, open, run};
#[cfg(unix)]
use crate::executor::recovery::{JOURNALS_DIR, RunLock};
#[cfg(unix)]
use crate::executor::run::GROUP_PROBE_DEADLINE;
#[cfg(unix)]
use crate::executor::sim_tree::scratch;
use crate::mcp::wire::MAX_FRAME_BYTES;

/// Why a simulation could not be driven to its assertions.
#[derive(Debug, Error)]
enum SimError {
    /// The scratch directory could not be made.
    #[error("scratch: {0}")]
    Scratch(#[from] crate::sim_error::SimError),
    /// A seeded draw was refused.
    #[error("seed: {0}")]
    Seed(#[from] lgwks_std::seeded::DrawError),
    /// A written line is not JSON.
    #[error("json: {0}")]
    Json(#[from] json::Error),
    /// A store command was refused.
    #[error("servers: {0}")]
    Server(#[from] ServerError),
    /// The state directory refused.
    #[error("executor: {0}")]
    Exec(#[from] ExecError),
    /// A directory could not be made.
    #[error("io: {0}")]
    Io(#[from] io::Error),
    /// A draw named no line of noise.
    #[error("no noise {0}")]
    Noise(usize),
    /// A copy of the store could not be read.
    #[error("store copy: {0}")]
    Copy(#[from] rusqlite::Error),
}

/// Seeds each sweep runs.
const SEEDS: u64 = 600;
/// How far the virtual clock moves for each read of a server's output.
const STEP: Duration = Duration::from_millis(25);

/// A server's output: its bytes in seeded pieces with silent reads between, then the end of
/// its output, or silence for ever.
struct Output<'a> {
    /// Everything it says.
    bytes: Vec<u8>,
    /// How much of it has been read.
    at: usize,
    /// The draws of this run.
    rng: Seeded,
    /// Whether it stays up once it has said everything.
    stays_open: bool,
    /// The virtual clock, moved by each read.
    clock: &'a Cell<Duration>,
}

impl Read for Output<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.clock.set(self.clock.get().saturating_add(STEP));
        let draw = self.rng.below(5).map_err(io::Error::other)?;
        let Some(left) = self.bytes.get(self.at..) else {
            return Err(io::Error::other("read past what the server says"));
        };
        if draw == 0 || (left.is_empty() && self.stays_open) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        // A long line comes in long pieces, so an oversize one arrives inside the bound.
        let piece = buffer.len().min(left.len().div_ceil(4));
        for (into, from) in buffer.iter_mut().zip(left.iter().take(piece)) {
            *into = *from;
        }
        self.at = self.at.saturating_add(piece);
        Ok(piece)
    }
}

/// What one conversation did.
struct Heard {
    /// The tools, or why there are none.
    said: Result<Tools, Down>,
    /// Every byte written to the server.
    written: Vec<u8>,
    /// The virtual time it took.
    took: Duration,
}

/// Runs the conversation over the bytes a server says, under the real bound.
fn hear(seed: u64, bytes: Vec<u8>, stays_open: bool, cancelled: bool) -> Heard {
    let clock = Cell::new(Duration::ZERO);
    let now = || clock.get();
    let cancel = AtomicBool::new(cancelled);
    let output = Bounded {
        inner: Output {
            bytes,
            at: 0,
            rng: Seeded::from_seed(seed),
            stays_open,
            clock: &clock,
        },
        now: &now,
        until: BOUND,
        cancelled: &cancel,
    };
    let mut written = Vec::new();
    let said = tools(&mut written, output);
    Heard {
        said,
        written,
        took: clock.get(),
    }
}

/// The messages as the bytes of a stream.
fn stream(messages: &[String]) -> Vec<u8> {
    messages
        .iter()
        .flat_map(|message| message.bytes().chain(std::iter::once(b'\n')))
        .collect()
}

/// A result reply to request `id`.
fn reply(id: usize, result: &Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

/// The answer to `initialize` of a server that offers tools.
fn offered() -> String {
    reply(
        1,
        &json!({ "protocolVersion": "2025-11-25", "capabilities": { "tools": {} } }),
    )
}

/// One `tools/list` page of the tools named, with `cursor` when there is a next one.
fn page(id: usize, names: &[String], cursor: Option<&str>) -> String {
    let listed: Vec<Value> = names.iter().map(|name| json!({ "name": name })).collect();
    let mut result = json!({ "tools": listed });
    if let (Some(map), Some(cursor)) = (result.as_object_mut(), cursor) {
        map.insert(String::from("nextCursor"), json!(cursor));
    }
    reply(id, &result)
}

/// The tool names numbered `from..to`.
fn names(from: usize, to: usize) -> Vec<String> {
    (from..to).map(|number| format!("tool_{number}")).collect()
}

/// What a client must pass over while it waits: a stray print, a notification, the server's
/// own requests, a reply to nothing and an object that is no message.
const NOISE: [&str; 6] = [
    "listening on stdio",
    r#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#,
    r#"{"jsonrpc":"2.0","id":"p","method":"ping"}"#,
    r#"{"jsonrpc":"2.0","id":"r","method":"roots/list"}"#,
    r#"{"jsonrpc":"2.0","id":999,"result":{}}"#,
    r#"{"level":"info"}"#,
];

/// Every line written, parsed.
fn written(heard: &Heard) -> Result<Vec<Value>, SimError> {
    heard
        .written
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| Ok(json::from_slice(line)?))
        .collect()
}

/// The method a written message asks, if it asks one.
fn method(message: &Value) -> Option<&str> {
    message.get("method").and_then(Value::as_str)
}

#[test]
fn sim_a_server_is_heard_through_noise_and_pages_in_either_era() -> Result<(), SimError> {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let stateless = rng.below(4)? == 0;
        let pages = 1 + rng.index(3)?;
        let each = rng.index(5)?;
        let mut messages = Vec::new();
        let (mut pings, mut other_requests) = (0_usize, 0_usize);
        if stateless {
            let no =
                json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32601, "message": "no" } });
            messages.push(no.to_string());
        } else {
            messages.push(offered());
        }
        for number in 0..pages {
            for _ in 0..rng.index(4)? {
                let noise = rng.index(NOISE.len())?;
                pings += usize::from(noise == 2);
                other_requests += usize::from(noise == 3);
                let line = NOISE.get(noise).ok_or(SimError::Noise(noise))?;
                messages.push(String::from(*line));
            }
            let next = format!("c{number}");
            let cursor = (number + 1 < pages).then_some(next.as_str());
            let listed = names(number * each, (number + 1) * each);
            messages.push(page(2 + number, &listed, cursor));
        }
        let heard = hear(seed, stream(&messages), true, false);
        let want = Tools {
            names: names(0, pages * each),
            more: false,
        };
        assert_eq!(heard.said, Ok(want), "seed {seed}");
        assert!(heard.took < BOUND, "seed {seed}: {:?}", heard.took);
        assert!(heard.written.len() < 16 * 1024, "seed {seed}: under a pipe");

        let sent = written(&heard)?;
        assert_eq!(
            sent.first().and_then(method),
            Some("initialize"),
            "seed {seed}"
        );
        let said_ready = sent
            .iter()
            .any(|message| method(message) == Some("notifications/initialized"));
        assert_eq!(said_ready, !stateless, "seed {seed}: the handshake's end");
        let lists: Vec<&Value> = sent
            .iter()
            .filter(|message| method(message) == Some("tools/list"))
            .collect();
        assert_eq!(lists.len(), pages, "seed {seed}: one ask a page");
        for (number, list) in lists.iter().enumerate() {
            let params = list.get("params");
            let versioned = params
                .and_then(|params| params.get("_meta"))
                .and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion"));
            assert_eq!(versioned.is_some(), stateless, "seed {seed}: the era");
            let cursor = params
                .and_then(|params| params.get("cursor"))
                .and_then(Value::as_str);
            let want = number.checked_sub(1).map(|last| format!("c{last}"));
            assert_eq!(cursor, want.as_deref(), "seed {seed}: the cursor");
        }
        let ponged = sent
            .iter()
            .filter(|message| message.get("id") == Some(&json!("p")))
            .filter(|message| message.get("result") == Some(&json!({})))
            .count();
        let refused = sent
            .iter()
            .filter(|message| message.get("id") == Some(&json!("r")))
            .filter(|message| {
                message.get("error").and_then(|error| error.get("code")) == Some(&json!(-32601))
            })
            .count();
        assert_eq!((ponged, refused), (pings, other_requests), "seed {seed}");
    }
    Ok(())
}

#[test]
fn sim_a_broken_or_silent_server_ends_with_its_reason() {
    let refusal = json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32000 } }).to_string();
    let bare = json!({ "jsonrpc": "2.0", "id": 2, "error": {} }).to_string();
    let nameless = reply(2, &json!({ "tools": [{}] }));
    let unlisted = reply(2, &json!({}));
    for seed in 0..40 {
        // A server that says nothing, or stops part way: it stays up, or ends its output.
        for said in [Vec::new(), vec![offered()]] {
            let heard = hear(seed, stream(&said), true, false);
            assert_eq!(heard.said, Err(Down::TimedOut), "seed {seed}");
            assert_eq!(heard.took, BOUND, "seed {seed}: at its bound, not past it");
            let heard = hear(seed, stream(&said), false, false);
            assert_eq!(heard.said, Err(Down::Closed), "seed {seed}");
        }
        let stopped = hear(seed, stream(&[offered()]), true, true);
        assert_eq!(stopped.said, Err(Down::Stopped), "seed {seed}");
        assert_eq!(stopped.took, Duration::ZERO, "seed {seed}: nothing read");
        for (answer, want) in [
            (&refusal, Down::Refused(-32000)),
            (&bare, Down::Refused(-32603)),
            (&nameless, Down::NotMcp),
            (&unlisted, Down::NotMcp),
        ] {
            let heard = hear(seed, stream(&[offered(), answer.clone()]), true, false);
            assert_eq!(heard.said, Err(want), "seed {seed}: {answer}");
        }
    }
    let long = "x".repeat(MAX_FRAME_BYTES + 1);
    let heard = hear(1, stream(&[long]), true, false);
    assert_eq!(heard.said, Err(Down::TooLarge), "a line past the bound");

    // The server's lines are counted: the answer on the last one is heard, one later is not.
    for (noise, want_heard) in [(MAX_FRAMES - 2, true), (MAX_FRAMES - 1, false)] {
        let mut said = vec![offered()];
        said.extend((0..noise).map(|_| String::from("noise")));
        said.push(page(2, &names(0, 1), None));
        let heard = hear(2, stream(&said), true, false);
        assert_eq!(heard.said.is_ok(), want_heard, "{noise}: {:?}", heard.said);
    }

    /// An input its server has closed.
    struct Gone;
    impl Write for Gone {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    assert_eq!(
        tools(Gone, io::empty()),
        Err(Down::Closed),
        "a closed input"
    );
}

#[test]
fn sim_what_is_kept_of_a_server_is_bounded() -> Result<(), SimError> {
    let kept = |said: &[String]| hear(4, stream(said), true, false).said;
    let shape = |said: Result<Tools, Down>| said.map(|tools| (tools.names.len(), tools.more));
    for (count, more) in [(MAX_TOOLS, false), (MAX_TOOLS + 1, true)] {
        let said = kept(&[offered(), page(2, &names(0, count), None)]);
        assert_eq!(shape(said), Ok((MAX_TOOLS, more)), "{count} tools");
    }
    for (pages, more) in [(MAX_PAGES, false), (MAX_PAGES + 1, true)] {
        let mut said = vec![offered()];
        said.extend((0..pages).map(|number| {
            let cursor = (number + 1 < pages).then_some("next");
            page(2 + number, &names(number, number + 1), cursor)
        }));
        let count = pages.min(MAX_PAGES);
        assert_eq!(shape(kept(&said)), Ok((count, more)), "{pages} pages");
    }
    for (length, want) in [(MAX_CURSOR_BYTES, 2), (MAX_CURSOR_BYTES + 1, 1)] {
        let cursor = "c".repeat(length);
        let said = [
            offered(),
            page(2, &names(0, 1), Some(&cursor)),
            page(3, &names(1, 2), None),
        ];
        assert_eq!(shape(kept(&said)), Ok((want, want == 1)), "{length} bytes");
    }
    let odd = format!("a\u{1b}\n{}", "b".repeat(MAX_NAME_CHARS));
    let said = kept(&[offered(), page(2, &[odd], None)]);
    let want = format!("a{}", "b".repeat(MAX_NAME_CHARS - 1));
    assert_eq!(said.map(|tools| tools.names), Ok(vec![want]), "a name");

    // A server with no tools capability is not asked for them.
    let quiet = reply(1, &json!({ "capabilities": { "prompts": {} } }));
    let heard = hear(3, stream(&[quiet]), true, false);
    assert_eq!(written(&heard)?.len(), 1, "initialize alone");
    assert_eq!(shape(heard.said), Ok((0, false)), "no tools offered");

    let some = |names: &[&str], more| {
        Ok(Tools {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            more,
        })
    };
    assert_eq!(row("a", &some(&["x", "y"], false)), "a: tools (2): x, y");
    assert_eq!(row("a", &some(&["x"], true)), "a: tools (1+): x");
    assert_eq!(row("a", &some(&[], false)), "a: no tools");
    assert_eq!(
        row("a", &Err(Down::TimedOut)),
        "a: down (no answer within 10 s)"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn sim_a_listing_says_why_each_server_is_down() -> Result<(), SimError> {
    let state = scratch("larry-mcp-listing")?;
    let at = state.display().to_string();
    let read = move |name: &str| match name {
        "LARRY_STATE_DIR" => Some(at.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        _ => None,
    };
    let running = AtomicBool::new(false);
    assert_eq!(listing(&read, &running)?, [NONE_ADDED], "an empty store");

    let mut out = Vec::new();
    run(&read, &["add", "ends", "/bin/sh", "-c", "exit 0"], &mut out)?;
    run(
        &read,
        &["add", "gone", "no-such-program-anywhere"],
        &mut out,
    )?;
    run(&read, &["add", "held", "/bin/sh", "-c", "exit 0"], &mut out)?;
    let (ledger, tenant) = open(&read)?;
    std::fs::create_dir_all(state.join(JOURNALS_DIR))?;
    let lock = RunLock::take(&state, &format!("mcp-{tenant}-held"))?;
    assert!(lock.is_some(), "the lock was free");
    let rows = listing(&read, &running)?;
    let said = |name: &str, why: &str| {
        let prefix = format!("{name}: down (");
        rows.iter()
            .any(|row| row.starts_with(&prefix) && row.contains(why))
    };
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(said("ends", "closed before"), "{rows:?}");
    assert!(said("gone", "no-such-program-anywhere"), "{rows:?}");
    assert!(said("held", "another larry"), "{rows:?}");
    assert!(ledger.live_tasks()?.is_empty(), "every group's row is gone");

    running.store(true, Ordering::Release);
    run(&read, &["remove", "gone"], &mut out)?;
    run(&read, &["remove", "held"], &mut out)?;
    let rows = listing(&read, &running)?;
    assert_eq!(rows, ["ends: down (the listing was stopped)"], "cancelled");
    Ok(())
}

/// Stores one server, a shell running `script`, lists it, and returns what it wrote to `seen`.
/// A relative name: the file lands wherever the server was started. Every variable the host
/// does not name answers `other`.
#[cfg(unix)]
fn seen_by_a_listed_server(script: &str, other: Option<&'static str>) -> Result<String, SimError> {
    let state = scratch("larry-mcp-peek-state")?;
    let home = scratch("larry-mcp-peek-home")?;
    let (at, house) = (state.display().to_string(), home.display().to_string());
    let read = move |name: &str| match name {
        "LARRY_STATE_DIR" => Some(at.clone()),
        "HOME" => Some(house.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        _ => other.map(String::from),
    };
    let mut out = Vec::new();
    run(&read, &["add", "peek", "/bin/sh", "-c", script], &mut out)?;
    listing(&read, &AtomicBool::new(false))?;
    Ok(std::fs::read_to_string(home.join("seen"))?)
}

/// CWE-770 (no bound on what a child may use): a stored server starts under the tenant's one
/// command-limits row (larry#499), as every command does.
#[cfg(unix)]
#[test]
fn sim_a_listed_server_starts_under_the_tenants_limits() -> Result<(), SimError> {
    let seen = seen_by_a_listed_server("ulimit -n > seen", None)?;
    assert_eq!(seen.trim(), "4096", "the shipped open-files limit");
    Ok(())
}

/// openvax/mhctools#620: Darwin refuses `killpg` on a group of zombies with `EPERM`. A server
/// that has exited is therefore reaped before its group is signalled, or the end of its listing
/// waits out the whole group bound (larry#685).
#[cfg(unix)]
#[test]
fn sim_a_server_that_exited_is_ended_inside_the_group_bound() -> Result<(), SimError> {
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    let started = clock.now();
    let seen = seen_by_a_listed_server("echo done > seen", None)?;
    let took = clock.now().saturating_sub(started);
    assert_eq!(seen.trim(), "done", "the server ran and exited");
    assert!(
        took < GROUP_PROBE_DEADLINE,
        "the listing waited out the group bound: {took:?}"
    );
    Ok(())
}

/// CWE-639 (a record keyed to no owner is anyone's): the process row a listing records for a
/// server names the tenant that listed it, as a command's does (larry#781). The server copies
/// the store while it is held in it.
#[cfg(unix)]
#[test]
fn sim_a_listed_servers_row_names_its_tenant() -> Result<(), SimError> {
    let state = scratch("larry-mcp-row-state")?;
    let home = scratch("larry-mcp-row-home")?;
    let (at, house) = (state.display().to_string(), home.display().to_string());
    let script = format!("cp '{at}'/executor.db* .");
    let read = move |name: &str| match name {
        "LARRY_STATE_DIR" => Some(at.clone()),
        "HOME" => Some(house.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        _ => None,
    };
    let mut out = Vec::new();
    run(&read, &["add", "peek", "/bin/sh", "-c", &script], &mut out)?;
    listing(&read, &AtomicBool::new(false))?;
    let (_, tenant) = open(&read)?;

    let seen = Connection::open(home.join("executor.db"))?;
    let owner: String = seen.query_row(
        "SELECT tenant FROM live_groups WHERE task_id = ?1",
        [format!("mcp-{tenant}-peek")],
        |row| row.get(0),
    )?;
    assert_eq!(owner, tenant, "the row of a held server names its tenant");
    Ok(())
}

/// CWE-526 (an environment that carries what a child was never meant to read): a stored server
/// starts in the person's home with PATH, HOME and LANG alone, beside what its shell adds.
#[cfg(unix)]
#[test]
fn sim_a_server_starts_at_home_with_no_inherited_environment() -> Result<(), SimError> {
    let seen = seen_by_a_listed_server("env > seen", Some("not-for-a-server"))?;
    let names: Vec<&str> = seen
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .collect();
    for name in ["PATH", "HOME"] {
        assert!(names.contains(&name), "{name} is given: {seen}");
    }
    let allowed = ["PATH", "HOME", "LANG", "PWD", "OLDPWD", "SHLVL", "_"];
    assert!(
        names.iter().all(|name| allowed.contains(name)),
        "nothing else is inherited: {names:?}"
    );
    assert!(!seen.contains("not-for-a-server"), "{seen}");
    Ok(())
}

/// Windows names the home `USERPROFILE` (larry#962): a stored server starts in the one home the
/// settings and the redactor read, an empty `HOME` unset, and in the state directory without one.
#[cfg(unix)]
#[test]
fn sim_a_server_starts_in_the_one_home() -> Result<(), SimError> {
    let state = scratch("larry-mcp-one-home-state")?;
    let home = scratch("larry-mcp-one-home")?;
    let (at, house) = (state.display().to_string(), home.display().to_string());
    let store = |name: &str| match name {
        "LARRY_STATE_DIR" => Some(at.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        _ => None,
    };
    let script = "echo here > seen";
    run(
        &store,
        &["add", "peek", "/bin/sh", "-c", script],
        &mut Vec::new(),
    )?;
    let cases = [
        (Some(house.as_str()), Some(at.as_str()), &home),
        (None, Some(house.as_str()), &home),
        (Some(""), Some(house.as_str()), &home),
        (Some(""), Some(""), &state),
        (None, None, &state),
    ];
    for (named, profile, started) in cases {
        let read = |name: &str| match name {
            "HOME" => named.map(String::from),
            "USERPROFILE" => profile.map(String::from),
            _ => store(name),
        };
        let rows = listing(&read, &AtomicBool::new(false))?;
        for place in [&home, &state] {
            let seen = place.join("seen");
            assert_eq!(
                seen.exists(),
                std::ptr::eq(place, started),
                "HOME {named:?}, USERPROFILE {profile:?}, in {}: {rows:?}",
                place.display()
            );
            if seen.exists() {
                std::fs::remove_file(seen)?;
            }
        }
    }
    Ok(())
}
