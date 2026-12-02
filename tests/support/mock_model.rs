//! Seeded mock model endpoint (larry#82, larry#205), shared by the tests and
//! benchmarks of the model client (#83), the MCP server (#84) and the harness
//! benchmark (#72), so none of them makes a paid model call.
//!
//! `POST /v1/chat/completions`, `/v1/messages` and `/v1/responses` (JSON; a body with
//! `"stream": true`, as every session request is (larry#508), gets the same reply as its
//! path's server-sent events, and a fault that breaks the bytes stays a whole body). One seed fixes
//! every response: the reply for request number `n` is a pure function of the
//! seed, `n` and the request body, so the same seed and the same request
//! sequence give byte-identical responses and the same trace hash. The trace
//! hash is a BLAKE3 chain over every request body and every planned response.
//!
//! Faults, scripted per request index or drawn from the seed at a per-mille
//! rate: a delay that blocks on a gate the test releases (no wall-clock
//! sleep), HTTP 429 with `Retry-After`, an unparseable 200 body, a body
//! truncated against its declared length, and 5xx. Bounds: a request-body cap
//! (413) and a concurrent-connection cap (503). The server runs inside the
//! caller's `std::thread::scope` on port 0 of a loopback address
//! (`Config::host`, `127.0.0.1` unless set), so every thread is joined.
//!
//! Use from a test target with `#[path = "support/http_wire.rs"] mod http_wire;`
//! and `#[path = "support/mock_model.rs"] mod mock_model;` (no `mod.rs`, so
//! cargo never mistakes the support directory for a test target).

use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::num::TryFromIntError;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, Scope};
use std::time::Duration;

use lgwks_std::hash::Hasher;
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::{DrawError, Seeded};

use crate::http_wire::{Refusal, Request, read_request, render};

#[path = "mock_replies.rs"]
mod replies;
#[path = "mock_stream.rs"]
mod stream;

use replies::{completion, with_cache_usage, with_choice, without_finish, without_usage};

/// Socket read and write bound for every connection.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest declared body the mock drains after refusing it with a 413, so the
/// refusal is not lost to a connection reset.
const DRAIN_LIMIT: usize = 65_536;
/// How many request bodies the mock keeps for `requests()`.
const MAX_RECORDED: usize = 256;
/// Words the mock composes replies from.
const VOCAB: [&str; 16] = [
    "plan", "patch", "verify", "stage", "commit", "receipt", "journal", "tenant", "fence", "gate",
    "seed", "replay", "intent", "grant", "owner", "tick",
];
/// Statuses a drawn 5xx fault picks from.
const SERVER_ERRORS: [u16; 4] = [500, 502, 503, 504];

/// One injected failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    /// Hold the reply until the test calls [`Handle::release_delayed`].
    Delay,
    /// Answer 429 with a `Retry-After` header.
    RateLimit {
        /// Seconds the `Retry-After` header carries.
        retry_after_secs: u32,
    },
    /// Answer 200 with a body that is not JSON.
    MalformedJson,
    /// Declare the full length, send half the body, close.
    TruncatedBody,
    /// Answer a 5xx status.
    ServerError {
        /// The 5xx status code.
        status: u16,
    },
    /// Answer 200 the way OpenRouter does through 9router (larry#128):
    /// keepalive whitespace, the document, then `data: [DONE]` on its line.
    PaddedDone,
    /// Answer `status` with an error message an upstream could use against a
    /// terminal: escape sequences, a newline, and 4 KiB of text.
    HostileRefusal {
        /// The status code.
        status: u16,
    },
    /// Answer 200 with the good reply whose `finish_reason` is `reason`: a gateway
    /// that stopped at its token limit (`length`) or a filter (`content_filter`) and
    /// sent what it had (larry#396).
    Finish {
        /// The `finish_reason` the reply carries. Empty removes the member from a chat
        /// reply: a gateway that cut the reply and said nothing (larry#513).
        reason: &'static str,
    },
    /// Answer 200 with the good reply whose content is empty (larry#396).
    EmptyContent,
}

/// The message a [`Fault::HostileRefusal`] carries.
pub(crate) fn hostile_message() -> String {
    format!("\u{1b}[31mexpired\nkey\u{7}{}", "x".repeat(4096))
}

/// What one mock server does.
#[derive(Debug, Clone)]
pub(crate) struct Config {
    /// The seed that fixes every response and the trace hash.
    pub(crate) seed: u64,
    /// The loopback address the server binds (larry#615: `::1` too).
    pub(crate) host: IpAddr,
    /// Largest accepted request body, in bytes; more is refused with 413.
    pub(crate) max_body_bytes: usize,
    /// Most concurrently handled connections; more is refused with 503.
    pub(crate) max_connections: usize,
    /// Fault for request index `n` (`None` is a clean reply); indexes past the
    /// end draw from the seed at `fault_per_mille`.
    pub(crate) script: Vec<Option<Fault>>,
    /// Chance in 1000 that an unscripted request draws a fault.
    pub(crate) fault_per_mille: u32,
    /// Reply content for request index `n` (larry#93: a terminal session's
    /// scripted commands); indexes past the end compose words from the seed.
    pub(crate) contents: Vec<String>,
    /// When set, every reply carries no `usage` block, the way many
    /// OpenAI-compatible proxies answer (larry#204): the client must settle
    /// the call at its reservation, never at zero.
    pub(crate) omit_usage: bool,
    /// When set, every reply's `usage` says this many prompt tokens were read
    /// from the cache and this many written to it (larry#230), the chat shape's
    /// `prompt_tokens_details`.
    pub(crate) cache_usage: Option<(u64, u64)>,
    /// When set, a request must carry exactly one `User-Agent` header with this
    /// value or it is refused with a 400 (larry#230).
    pub(crate) user_agent: Option<String>,
    /// When set, a connection stays open after a whole reply and serves the next
    /// request, as a real gateway does (larry#692).
    pub(crate) keep_alive: bool,
    /// Counts the connections accepted; a test keeps a clone to read it.
    pub(crate) accepted: Arc<AtomicUsize>,
}

impl Config {
    /// Fault-free defaults: 64 KiB body cap, 8 connections.
    pub(crate) fn seeded(seed: u64) -> Self {
        Self {
            seed,
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            max_body_bytes: 65_536,
            max_connections: 8,
            script: Vec::new(),
            fault_per_mille: 0,
            contents: Vec::new(),
            omit_usage: false,
            cache_usage: None,
            user_agent: None,
            keep_alive: false,
            accepted: Arc::default(),
        }
    }
}

/// An internal failure composing a reply; answered as a 500, never a panic.
#[derive(Debug)]
enum Failure {
    /// A bounded draw had no value.
    Draw(DrawError),
    /// A reply failed to encode.
    Encode(json::Error),
    /// A count did not fit its target type.
    Number(TryFromIntError),
    /// A fixed table lacked an entry.
    Table,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Draw(ref cause) => write!(out, "draw failed: {cause}"),
            Self::Encode(ref cause) => write!(out, "encode failed: {cause}"),
            Self::Number(ref cause) => write!(out, "count out of range: {cause}"),
            Self::Table => out.write_str("fixed table entry missing"),
        }
    }
}

impl From<DrawError> for Failure {
    fn from(cause: DrawError) -> Self {
        Self::Draw(cause)
    }
}

impl From<json::Error> for Failure {
    fn from(cause: json::Error) -> Self {
        Self::Encode(cause)
    }
}

impl From<TryFromIntError> for Failure {
    fn from(cause: TryFromIntError) -> Self {
        Self::Number(cause)
    }
}

/// The response the mock committed to for one request.
struct Planned {
    /// HTTP status.
    status: u16,
    /// Extra headers.
    headers: Vec<(&'static str, String)>,
    /// Body bytes actually sent.
    body: Vec<u8>,
    /// Body length the head declares.
    declared_len: usize,
    /// Whether delivery waits on the gate.
    delayed: bool,
}

impl Planned {
    /// A reply that declares exactly the body it carries.
    fn whole(status: u16, headers: Vec<(&'static str, String)>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            declared_len: body.len(),
            body,
            delayed: false,
        }
    }
}

/// Arrival-ordered record of what the server saw and answered.
struct Ledger {
    /// Requests planned so far; also the next request's index.
    served: u64,
    /// Chain over every request and planned response.
    trace: Hasher,
    /// The first [`MAX_RECORDED`] request bodies.
    bodies: Vec<Vec<u8>>,
    /// The credential each recorded body carried, at the same index: the
    /// `Authorization` value, else the `x-api-key` value.
    authorizations: Vec<Option<String>>,
}

/// Shared server state.
struct State {
    /// The configuration.
    config: Config,
    /// Derived from the seed; the base every per-request stream hangs from.
    base: u64,
    /// Set by shutdown.
    stop: AtomicBool,
    /// Connections currently being handled.
    active: AtomicUsize,
    /// The request ledger.
    ledger: Mutex<Ledger>,
    /// Releases delayed replies; dropped on shutdown.
    gate_tx: Mutex<Option<SyncSender<()>>>,
    /// Delayed replies wait here.
    gate_rx: Mutex<Receiver<()>>,
    /// The bound address, used to wake the accept loop.
    addr: SocketAddr,
}

impl std::fmt::Debug for State {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("State")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

/// Lock, recovering the guard if a handler thread panicked.
fn locked<Item>(mutex: &Mutex<Item>) -> MutexGuard<'_, Item> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Drop the outcome of a socket operation whose failure is not acted on. A peer that hung up is the
/// fault the mock simulates, so no caller has anything further to do with a refusal.
fn settle<Done, Fail>(outcome: Result<Done, Fail>) {
    drop(outcome);
}

/// An OpenAI-shaped error body.
fn error_body(message: &str, kind: &str) -> Result<Vec<u8>, Failure> {
    let value = json!({ "error": { "message": message, "type": kind } });
    Ok(json::to_vec(&value)?)
}

/// A validation refusal.
fn reject(status: u16, message: &str) -> Result<Planned, Failure> {
    let body = error_body(message, "invalid_request_error")?;
    Ok(Planned::whole(status, Vec::new(), body))
}

/// The first eight bytes of the body's BLAKE3 digest, as a word.
fn fold(request: &Request) -> u64 {
    let mut hasher = Hasher::new();
    hasher.write_framed(request.path.as_bytes());
    hasher.write_framed(&request.body);
    let [b0, b1, b2, b3, b4, b5, b6, b7, ..] = *hasher.finalize().as_bytes();
    u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7])
}

impl State {
    /// Choose the fault for request `index`: the script first, then the seed.
    fn fault_for(&self, index: u64, rng: &mut Seeded) -> Result<Option<Fault>, Failure> {
        let roll = rng.below(1000)?;
        let kind = rng.below(4)?;
        let pick = rng.below(4)?;
        if let Some(&scripted) = self.config.script.get(usize::try_from(index)?) {
            return Ok(scripted);
        }
        if roll >= u64::from(self.config.fault_per_mille) {
            return Ok(None);
        }
        // A drawn fault never delays: a delay holds the client until the test
        // releases the gate, so it is scripted, never rolled.
        Ok(Some(match kind {
            0 => Fault::RateLimit {
                retry_after_secs: u32::try_from(pick)?.saturating_add(1),
            },
            1 => Fault::MalformedJson,
            2 => Fault::TruncatedBody,
            _ => Fault::ServerError {
                status: *SERVER_ERRORS
                    .get(usize::try_from(pick)?)
                    .ok_or(Failure::Table)?,
            },
        }))
    }

    /// Validate the request and compose the reply with its fault applied.
    /// Each provider path speaks its own shape: chat and messages carry
    /// `messages`, responses carries `input`; messages requires `max_tokens`.
    /// A body for the wrong path is a 4xx, never a completion. Credentials
    /// are recorded, never refused: the journey asserts each kind sent its
    /// own scheme.
    fn compose(&self, index: u64, request: &Request) -> Result<Planned, Failure> {
        let mut rng = Seeded::from_seed(self.base.wrapping_add(index).wrapping_add(fold(request)));
        let fault = self.fault_for(index, &mut rng)?;
        if !request.method.eq_ignore_ascii_case("POST") {
            return reject(405, "POST only");
        }
        if let Some(wanted) = self.config.user_agent.as_deref()
            && request.user_agents.iter().map(String::as_str).ne([wanted])
        {
            return reject(400, "exactly one user-agent, as configured, is required");
        }
        let Ok(body) = json::from_slice::<Value>(&request.body) else {
            return reject(400, "request body is not JSON");
        };
        let streamed = body.get("stream").and_then(Value::as_bool) == Some(true);
        let scripted = self.config.contents.get(usize::try_from(index)?);
        let validated = match request.path.as_str() {
            "/v1/chat/completions" => chat_fields(&body),
            "/v1/messages" => messages_fields(&body),
            "/v1/responses" => responses_fields(&body),
            _ => Err((404, "no such route")),
        };
        let model = match validated {
            Ok(model) => model,
            Err((status, message)) => return reject(status, message),
        };
        let good = completion(&request.path, model, request, &mut rng, scripted)?;
        let good = if self.config.omit_usage {
            without_usage(&good)?
        } else if let Some((cached, written)) = self.config.cache_usage {
            with_cache_usage(&good, cached, written)?
        } else {
            good
        };
        let planned = apply(fault, &request.path, good)?;
        let whole_only = matches!(
            fault,
            Some(Fault::MalformedJson | Fault::TruncatedBody | Fault::PaddedDone)
        );
        if !streamed || whole_only || planned.status != 200 {
            return Ok(planned);
        }
        let headers = vec![("Content-Type", String::from(stream::EVENT_STREAM))];
        Ok(Planned {
            delayed: planned.delayed,
            ..Planned::whole(200, headers, stream::events(&request.path, &planned.body)?)
        })
    }

    /// Take the next index, plan the reply, and chain both into the trace.
    fn record(&self, request: &Request) -> Result<Planned, Failure> {
        let mut ledger = locked(&self.ledger);
        let index = ledger.served;
        ledger.served = index.saturating_add(1);
        let planned = self.compose(index, request)?;
        ledger.trace.write_framed(&index.to_le_bytes());
        ledger.trace.write_framed(&request.body);
        ledger.trace.write_framed(&planned.status.to_le_bytes());
        ledger.trace.write_framed(&planned.body);
        ledger
            .trace
            .write_framed(&planned.declared_len.to_le_bytes());
        ledger.trace.write_framed(&[u8::from(planned.delayed)]);
        for header in &planned.headers {
            ledger.trace.write_framed(header.1.as_bytes());
        }
        if ledger.bodies.len() < MAX_RECORDED {
            ledger.bodies.push(request.body.clone());
            ledger.authorizations.push(
                request
                    .authorization
                    .clone()
                    .or_else(|| request.api_key.clone()),
            );
        }
        Ok(planned)
    }

    /// Block until the test releases a delayed reply or the server stops; true
    /// when it was released. A closed gate means the server is stopping, and the
    /// reply is sent regardless.
    fn wait_gate(&self) -> bool {
        locked(&self.gate_rx).recv().is_ok()
    }
}

/// The model id of a request body, or the refusal its shape earns.
fn model_of(body: &Value) -> Result<&str, (u16, &'static str)> {
    body.get("model")
        .and_then(Value::as_str)
        .ok_or((400, "model is required"))
}

/// The non-empty `messages` list of a chat-shaped body, or its refusal.
fn messages_of(body: &Value) -> Result<(), (u16, &'static str)> {
    match body.get("messages").and_then(Value::as_array) {
        None => Err((400, "messages is required")),
        Some(messages) if messages.is_empty() => Err((400, "messages is empty")),
        Some(_) => Ok(()),
    }
}

/// The model id of a chat-completions body after its shape checks.
fn chat_fields(body: &Value) -> Result<&str, (u16, &'static str)> {
    let model = model_of(body)?;
    messages_of(body)?;
    Ok(model)
}

/// The model id of a Messages body after its shape checks.
fn messages_fields(body: &Value) -> Result<&str, (u16, &'static str)> {
    let model = model_of(body)?;
    if body.get("max_tokens").and_then(Value::as_u64).is_none() {
        return Err((400, "max_tokens is required"));
    }
    messages_of(body)?;
    Ok(model)
}

/// The model id of a Responses body after its shape checks.
fn responses_fields(body: &Value) -> Result<&str, (u16, &'static str)> {
    let model = model_of(body)?;
    match body.get("input").and_then(Value::as_array) {
        None => Err((400, "input is required")),
        Some(input) if input.is_empty() => Err((400, "input is empty")),
        Some(_) => Ok(model),
    }
}

/// Apply `fault` to a good reply body for `path`.
fn apply(fault: Option<Fault>, path: &str, good: Vec<u8>) -> Result<Planned, Failure> {
    Ok(match fault {
        None => Planned::whole(200, Vec::new(), good),
        Some(Fault::Delay) => Planned {
            delayed: true,
            ..Planned::whole(200, Vec::new(), good)
        },
        Some(Fault::RateLimit { retry_after_secs }) => Planned::whole(
            429,
            vec![("Retry-After", retry_after_secs.to_string())],
            error_body("rate limit reached", "rate_limit_error")?,
        ),
        Some(Fault::MalformedJson) => Planned::whole(
            200,
            Vec::new(),
            String::from("{\"choices\":[{\"message\":<<not json>>").into_bytes(),
        ),
        Some(Fault::TruncatedBody) => {
            let declared_len = good.len();
            let cut = declared_len.checked_div(2).ok_or(Failure::Table)?;
            Planned {
                body: good.get(..cut).ok_or(Failure::Table)?.to_vec(),
                declared_len,
                ..Planned::whole(200, Vec::new(), Vec::new())
            }
        }
        Some(Fault::ServerError { status }) => Planned::whole(
            status,
            Vec::new(),
            error_body("upstream failure", "server_error")?,
        ),
        Some(Fault::PaddedDone) => {
            let mut body = b"\n\n         \n".to_vec();
            body.extend_from_slice(&good);
            body.extend_from_slice(b"data: [DONE]\n\n");
            Planned::whole(200, Vec::new(), body)
        }
        Some(Fault::HostileRefusal { status }) => Planned::whole(
            status,
            Vec::new(),
            error_body(&hostile_message(), "authentication_error")?,
        ),
        Some(Fault::Finish { reason: "" }) => {
            Planned::whole(200, Vec::new(), without_finish(&good)?)
        }
        Some(Fault::Finish { reason }) => Planned::whole(
            200,
            Vec::new(),
            with_choice(path, &good, "finish_reason", reason)?,
        ),
        Some(Fault::EmptyContent) => {
            Planned::whole(200, Vec::new(), with_choice(path, &good, "", "")?)
        }
    })
}

/// Write a transport-level refusal.
fn reply(stream: &mut TcpStream, status: u16, message: &str) {
    if let Ok(body) = error_body(message, "invalid_request_error") {
        settle(stream.write_all(&render(status, &[], &body, body.len(), true)));
    }
}

/// Answer a connection past the cap: read its request (so closing does not
/// reset the reply away), then 503 with a retry hint. Never planned or traced.
fn turn_away(stream: &mut TcpStream) {
    if let Ok(body) = error_body("too many connections", "server_error") {
        let headers = [("Retry-After", String::from("1"))];
        settle(stream.write_all(&render(503, &headers, &body, body.len(), true)));
    }
}

/// Serve one connection to completion; `admitted` is false past the cap.
fn handle(state: &State, mut stream: TcpStream, admitted: bool) {
    settle(stream.set_read_timeout(Some(IO_TIMEOUT)));
    settle(stream.set_write_timeout(Some(IO_TIMEOUT)));
    while answer_one(state, &mut stream, admitted) {}
    settle(stream.shutdown(Shutdown::Both));
}

/// Answer the next request on `stream`; true while the connection stays open.
fn answer_one(state: &State, stream: &mut TcpStream, admitted: bool) -> bool {
    match read_request(stream, state.config.max_body_bytes) {
        Ok(_) if !admitted => turn_away(stream),
        Ok(request) => match state.record(&request) {
            Ok(planned) => {
                if planned.delayed {
                    state.wait_gate();
                }
                // A cut body can only end with its connection.
                let close = !state.config.keep_alive || planned.body.len() != planned.declared_len;
                let bytes = render(
                    planned.status,
                    &planned.headers,
                    &planned.body,
                    planned.declared_len,
                    close,
                );
                return stream.write_all(&bytes).is_ok() && !close;
            }
            Err(cause) => reply(stream, 500, &cause.to_string()),
        },
        Err(Refusal::TooLarge { declared }) => {
            reply(stream, 413, "request body too large");
            settle(stream.shutdown(Shutdown::Write));
            if let (true, Ok(limit)) = (declared <= DRAIN_LIMIT, u64::try_from(declared)) {
                settle(io::copy(
                    &mut io::Read::take(stream, limit),
                    &mut io::sink(),
                ));
            }
        }
        Err(Refusal::Head) => reply(stream, 400, "malformed request head"),
        Err(Refusal::Text(ref cause)) => {
            reply(stream, 400, &format!("malformed request head: {cause}"));
        }
        Err(Refusal::Length(ref cause)) => {
            reply(stream, 400, &format!("malformed request head: {cause}"));
        }
        Err(Refusal::LengthRequired) => reply(stream, 411, "Content-Length is required"),
        Err(Refusal::Closed | Refusal::Io(..)) => {}
    }
    false
}

/// Accept until shutdown, handling each admitted connection on its own scoped
/// thread and answering 503 past the connection cap.
fn accept_loop<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    state: &Arc<State>,
    listener: &TcpListener,
) {
    let cap = state.config.max_connections;
    while let Ok((stream, _)) = listener.accept() {
        if state.stop.load(Ordering::SeqCst) {
            break;
        }
        let held = state.active.fetch_add(1, Ordering::SeqCst);
        // Past twice the cap a connection is dropped unanswered, so a flood
        // cannot grow the thread count without bound.
        if held >= cap.saturating_mul(2) {
            state.active.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        state.config.accepted.fetch_add(1, Ordering::SeqCst);
        let worker = Arc::clone(state);
        scope.spawn(move || {
            handle(&worker, stream, held < cap);
            worker.active.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// A running mock endpoint. Dropping it shuts the server down.
#[derive(Debug)]
pub(crate) struct Handle {
    /// Shared with the accept loop.
    state: Arc<State>,
}

impl Handle {
    /// The loopback address the server listens on.
    pub(crate) fn addr(&self) -> SocketAddr {
        self.state.addr
    }

    /// Hex BLAKE3 chain over every request and planned response so far.
    pub(crate) fn trace_hash(&self) -> String {
        locked(&self.state.ledger).trace.finalize().to_hex()
    }

    /// Requests planned so far.
    pub(crate) fn served(&self) -> u64 {
        locked(&self.state.ledger).served
    }

    /// The recorded request bodies, oldest first (at most 256).
    pub(crate) fn requests(&self) -> Vec<Vec<u8>> {
        locked(&self.state.ledger).bodies.clone()
    }

    /// The credential header of each recorded request, aligned with
    /// [`Self::requests`]: the `Authorization` value, else the `x-api-key`.
    pub(crate) fn authorizations(&self) -> Vec<Option<String>> {
        locked(&self.state.ledger).authorizations.clone()
    }

    /// Let one delayed reply through.
    pub(crate) fn release_delayed(&self) {
        if let Some(gate) = locked(&self.state.gate_tx).as_ref() {
            settle(gate.try_send(()));
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        *locked(&self.state.gate_tx) = None;
        settle(TcpStream::connect(self.state.addr));
    }
}

/// Bind port 0 of `config.host`, serve inside `scope`, and return the handle.
fn start<'scope, 'env>(scope: &'scope Scope<'scope, 'env>, config: Config) -> io::Result<Handle> {
    let listener = TcpListener::bind((config.host, 0))?;
    let addr = listener.local_addr()?;
    let (gate_tx, gate_rx) = sync_channel(64);
    let base = Seeded::from_seed(config.seed).next_u64();
    let state = Arc::new(State {
        config,
        base,
        stop: AtomicBool::new(false),
        active: AtomicUsize::new(0),
        ledger: Mutex::new(Ledger {
            served: 0,
            trace: Hasher::new(),
            bodies: Vec::new(),
            authorizations: Vec::new(),
        }),
        gate_tx: Mutex::new(Some(gate_tx)),
        gate_rx: Mutex::new(gate_rx),
        addr,
    });
    let accepting = Arc::clone(&state);
    scope.spawn(move || accept_loop(scope, &accepting, &listener));
    Ok(Handle { state })
}

/// Run `body` against a fresh mock endpoint and join every server thread
/// before returning.
pub(crate) fn run<Out, Fail: From<io::Error>>(
    config: Config,
    body: impl FnOnce(&Handle) -> Result<Out, Fail>,
) -> Result<Out, Fail> {
    thread::scope(|scope| {
        let handle = start(scope, config)?;
        body(&handle)
    })
}
