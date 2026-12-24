//! Asks the stored MCP servers for their tools over stdio (larry#685): `initialize`,
//! `notifications/initialized` and `tools/list` with its cursors (MCP 2025-11-25), or the
//! stateless `tools/list` of 2026-07-28 when `initialize` is refused. What a server may cost is
//! bounded: its time, a frame, the frames, the pages, a cursor, the tools and a name.

use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lgwks_macros::Error;
use lgwks_std::json::{self, Map, Value, json};

use super::mcp_servers::{NONE_ADDED, ServerError, open, stored};
use super::recovery::{JOURNALS_DIR, RunLock, run_held};
use super::rlimit::CommandLimits;
use super::run::with_server;
use super::{ExecError, Ledger, home_of, state_dir};
use crate::mcp::wire::{self, Envelope, Frame};

/// How long a server has to name its tools, from its start.
const BOUND: Duration = Duration::from_secs(10);
/// Most lines read from one server, whatever they hold.
const MAX_FRAMES: u32 = 64;
/// Most `tools/list` pages asked of one server.
const MAX_PAGES: usize = 8;
/// Longest cursor sent back, so what is written never fills the server's input pipe.
const MAX_CURSOR_BYTES: usize = 512;
/// Most tools kept of one server.
const MAX_TOOLS: usize = 256;
/// Most characters kept of a tool's name.
const MAX_NAME_CHARS: usize = 128;

/// Why a server is listed as down.
#[derive(Debug, Error, PartialEq, Eq)]
enum Down {
    /// Its bound passed.
    #[error("no answer within 10 s")]
    TimedOut,
    /// Its input or output closed before the answer.
    #[error("it closed before it answered")]
    Closed,
    /// It answered `tools/list` with a JSON-RPC error.
    #[error("it refused tools/list with error {0}")]
    Refused(i64),
    /// One of its lines was past the frame bound.
    #[error("it sent a message over 1 MiB")]
    TooLarge,
    /// What it said is not the protocol, or never reached the answer.
    #[error("it did not answer in MCP")]
    NotMcp,
    /// The person left, or the frontend was stopped.
    #[error("the listing was stopped")]
    Stopped,
    /// Another `larry` on this state directory holds it.
    #[error("another larry is listing it")]
    Busy,
    /// It could not be started, recorded or ended.
    #[error("{0}")]
    Fault(String),
}

/// What a server offers.
#[derive(Debug, PartialEq, Eq)]
struct Tools {
    /// The names, in the server's order.
    names: Vec<String>,
    /// Whether it had more than were kept.
    more: bool,
}

/// A server's output read until a deadline or a cancel. The stream under it times its own reads
/// out, so both are seen while the server is silent.
struct Bounded<'a, R> {
    /// The stream.
    inner: R,
    /// The timeline the deadline is read on.
    now: &'a dyn Fn() -> Duration,
    /// The deadline.
    until: Duration,
    /// Set to end the read.
    cancelled: &'a AtomicBool,
}

impl<R: Read> Read for Bounded<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Err(io::Error::other(Down::Stopped));
            }
            if (self.now)() >= self.until {
                return Err(io::Error::other(Down::TimedOut));
            }
            match self.inner.read(buffer) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                read => return read,
            }
        }
    }
}

/// Why a read or a write ended: what [`Bounded`] said, else the server is gone.
fn lost(error: io::Error) -> Down {
    match error.downcast::<Down>() {
        Ok(down) => down,
        Err(_gone) => Down::Closed,
    }
}

/// The two ends of one conversation.
struct Talk<W, R> {
    /// The server's input.
    input: W,
    /// The server's output.
    output: BufReader<R>,
    /// Lines still to be read from it.
    frames: u32,
}

impl<W: Write, R: Read> Talk<W, R> {
    /// Writes one frame as one line.
    fn send(&mut self, frame: &Value) -> Result<(), Down> {
        let mut line = json::to_vec(frame).map_err(|cause| Down::Fault(cause.to_string()))?;
        line.push(b'\n');
        self.input
            .write_all(&line)
            .and_then(|()| self.input.flush())
            .map_err(lost)
    }

    /// Sends request `id` and reads to its response: its result, or its error code. A line that
    /// is no JSON object is a stray print and a notification asks nothing; both are counted. A
    /// request of the server's own is answered, `ping` with an empty result.
    fn ask(&mut self, id: usize, method: &str, params: Value) -> Result<Result<Map, i64>, Down> {
        let id = json!(id);
        self.send(&wire::request(&id, method, params))?;
        loop {
            self.frames = self.frames.checked_sub(1).ok_or(Down::NotMcp)?;
            let read = wire::read_frame(&mut self.output, wire::MAX_FRAME_BYTES).map_err(lost)?;
            let line = match read {
                Frame::Line(line) => line,
                Frame::Oversized => return Err(Down::TooLarge),
                Frame::End => return Err(Down::Closed),
            };
            let Ok(frame) = wire::object(&line) else {
                continue;
            };
            match wire::envelope(&frame) {
                Ok(Envelope::Request {
                    id: theirs, method, ..
                }) => {
                    let reply = if method == "ping" {
                        wire::result(theirs, json!({}))
                    } else {
                        wire::error(theirs, wire::METHOD_NOT_FOUND, "method not found")
                    };
                    self.send(&reply)?;
                }
                Ok(Envelope::Response) if frame.get("id") == Some(&id) => {
                    return Ok(answer(&frame));
                }
                Ok(Envelope::Response | Envelope::Notification { .. }) => {}
                // An object that is no JSON-RPC message is owed the error the protocol names,
                // and a notification with bad params is owed silence.
                Err(owed) => {
                    if let Some(reply) = owed {
                        self.send(&reply)?;
                    }
                }
            }
        }
    }
}

/// A response's result object, or its error code; one with neither is an internal error.
fn answer(frame: &Map) -> Result<Map, i64> {
    if let Some(result) = frame.get("result").and_then(Value::as_object) {
        return Ok(result.clone());
    }
    let code = frame.get("error").and_then(|error| error.get("code"));
    Err(match code.and_then(Value::as_i64) {
        Some(code) => code,
        None => wire::INTERNAL_ERROR,
    })
}

/// The tools of the server behind `input` and `output`.
fn tools(input: impl Write, output: impl Read) -> Result<Tools, Down> {
    let mut talk = Talk {
        input,
        output: BufReader::new(output),
        frames: MAX_FRAMES,
    };
    let opening = json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {},
        "clientInfo": { "name": "larry", "version": env!("CARGO_PKG_VERSION") },
    });
    let meta = match talk.ask(1, "initialize", opening)? {
        Ok(offered) => {
            let offers = offered.get("capabilities").and_then(|can| can.get("tools"));
            if offers.is_none() {
                return Ok(Tools {
                    names: Vec::new(),
                    more: false,
                });
            }
            talk.send(&wire::notification("notifications/initialized", json!({})))?;
            None
        }
        // No handshake: the server speaks the stateless revision, or refuses the next ask too.
        Err(_code) => Some(json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        })),
    };
    let mut names = Vec::new();
    let mut cursor: Option<String> = None;
    for id in (2..).take(MAX_PAGES) {
        let mut params = Map::new();
        if let Some(ref meta) = meta {
            params.insert(String::from("_meta"), meta.clone());
        }
        if let Some(cursor) = cursor.take() {
            params.insert(String::from("cursor"), json!(cursor));
        }
        let page = talk
            .ask(id, "tools/list", Value::Object(params))?
            .map_err(Down::Refused)?;
        for tool in page
            .get("tools")
            .and_then(Value::as_array)
            .ok_or(Down::NotMcp)?
        {
            if names.len() == MAX_TOOLS {
                return Ok(Tools { names, more: true });
            }
            let name = tool.get("name").and_then(Value::as_str);
            let name = name.ok_or(Down::NotMcp)?.chars();
            names.push(
                name.filter(|character| !character.is_control())
                    .take(MAX_NAME_CHARS)
                    .collect::<String>(),
            );
        }
        match page.get("nextCursor").and_then(Value::as_str) {
            None => return Ok(Tools { names, more: false }),
            Some(next) if next.len() > MAX_CURSOR_BYTES => break,
            Some(next) => cursor = Some(next.to_owned()),
        }
    }
    Ok(Tools { names, more: true })
}

/// The row `/mcp` shows for one server.
fn row(name: &str, said: &Result<Tools, Down>) -> String {
    match *said {
        Err(ref down) => format!("{name}: down ({down})"),
        Ok(ref tools) if tools.names.is_empty() => format!("{name}: no tools"),
        Ok(ref tools) => {
            let more = if tools.more { "+" } else { "" };
            let count = tools.names.len();
            format!("{name}: tools ({count}{more}): {}", tools.names.join(", "))
        }
    }
}

/// What every server of one listing shares.
struct Host<'a> {
    /// The state directory.
    state: &'a Path,
    /// Where each server starts: the person's home, never the folder Larry works in.
    home: &'a Path,
    /// The PATH a server is looked up and started with.
    path: &'a str,
    /// The tenant that listed them, which each server's process row names.
    tenant: &'a str,
    /// The tenant's limits, which every server starts under.
    limits: CommandLimits,
    /// Set to end every conversation.
    cancelled: &'a AtomicBool,
}

/// Starts the server `command`, asks it and ends it, under the run lock of `task`.
fn probe(host: &Host<'_>, command: &[String], task: &str) -> Result<Tools, Down> {
    let fault = |error: ExecError| Down::Fault(error.to_string());
    let ledger = Ledger::open(host.state).map_err(fault)?;
    let clock = crate::runtime::live_clock().map_err(|error| fault(ExecError::Gate(error)))?;
    let lock = RunLock::take(host.state, task).map_err(fault)?;
    let lock = lock.ok_or(Down::Busy)?;
    let until = clock.now().saturating_add(BOUND);
    let now = || clock.now();
    let said = with_server(
        command,
        (host.home, host.path),
        (&clock, &ledger, host.tenant, task, host.limits),
        |input, output| {
            let output = Bounded {
                inner: output,
                now: &now,
                until,
                cancelled: host.cancelled,
            };
            tools(input, output)
        },
    );
    lock.release().map_err(fault)?;
    said.map_err(fault)?
}

/// What `/mcp` shows: each stored server of the tenant and its tools, or why it is down. The
/// servers, at most 16, are asked at once, each within its bound and under the tenant's
/// limits row; `cancelled` ends them all.
///
/// # Errors
///
/// [`ServerError`] when the state directory or the store refuses, a damaged limits row
/// included: nothing is started.
pub(crate) fn listing(
    read: &impl Fn(&str) -> Option<String>,
    cancelled: &AtomicBool,
) -> Result<Vec<String>, ServerError> {
    let state = state_dir(read)?;
    let (ledger, tenant) = open(read)?;
    let servers = stored(&ledger, &tenant)?;
    if servers.is_empty() {
        return Ok(vec![NONE_ADDED.to_owned()]);
    }
    std::fs::create_dir_all(state.join(JOURNALS_DIR)).map_err(ExecError::Journals)?;
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    // A listing a kill -9 ended left its servers running: their groups are reaped first.
    ledger.reap(&clock, |task| Ok(run_held(&state, task)))?;
    let path = read("PATH").ok_or(ExecError::PathUnset)?;
    let home = match home_of(read) {
        Some(home) => PathBuf::from(home),
        None => state.clone(),
    };
    let host = Host {
        state: &state,
        home: &home,
        path: &path,
        tenant: &tenant,
        limits: ledger.command_limits(&tenant)?,
        cancelled,
    };
    Ok(std::thread::scope(|scope| {
        let host = &host;
        // Every server is started before the first is joined: one bound for them all.
        let mut asked = Vec::new();
        for (name, command) in servers {
            let task = format!("mcp-{tenant}-{name}");
            asked.push((name, scope.spawn(move || probe(host, &command, &task))));
        }
        asked
            .into_iter()
            .map(|(name, probed)| {
                let said = match probed.join() {
                    Ok(said) => said,
                    Err(panic) => Err(Down::Fault(crate::panic_text(&*panic))),
                };
                row(&name, &said)
            })
            .collect()
    }))
}

/// Seeded simulations of the conversation with a server.
#[cfg(test)]
#[path = "sim_mcp_probe.rs"]
mod sim;
