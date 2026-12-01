//! One HTTP exchange a person's cancel can leave (larry#522, ADR 0157), on connections the model
//! client keeps (larry#692, ADR 0172). Every exchange of one client goes through one
//! `lgwks_std::http::Client`, so a later call to the route reuses the connection an earlier one
//! opened and pays no second TCP and TLS handshake. A POST that fails on a kept connection is not
//! sent again: it may already have been received and billed (RFC 9112 section 9.3.1 retries only
//! what is idempotent). `lgwks_std::http` is blocking and takes no cancel, so an exchange with a
//! cancel to hear runs on its own named thread while the caller waits beside it and polls the
//! cancel. A caller that leaves is answered at once; the thread is held by the client that started
//! it, ends at the route's deadline, and until then that client sends nothing more. A streamed
//! exchange (larry#508, ADR 0239) always runs on its thread and hands each server-sent event to
//! the caller through a bounded channel as it lands, so the caller hears the model write and
//! still polls the cancel between events.

use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use lgwks_std::http::{Client, Options, PoolConfig, Response, SseStream, StreamResponse};

use super::ModelError;
use super::client::map_transport;

/// The longest a waiting caller goes without looking at the cancel.
const CANCEL_POLL: Duration = Duration::from_millis(25);

/// How long a kept connection may sit idle: long enough to outlast a command a turn runs between
/// two calls (the library's 15 s would drop it), and under the 60 s at which common load balancers
/// close an idle connection.
const IDLE_AGE: Duration = Duration::from_secs(50);

/// Parts a streamed exchange may hold for a caller that has not taken them: the network read
/// waits past it, so a slow caller costs the stream time, never memory.
const HEARD_BOUND: usize = 64;

/// What one exchange came to.
type Answer = Result<Response, ModelError>;

/// The cancel a waiting exchange polls.
pub(super) type Cancel<'cancel> = &'cancel dyn Fn() -> bool;

/// Sets a route's address rule and name lookup on the kept client's options.
type Dial = Box<dyn Fn(Options) -> Options + Send + Sync>;

/// What a streamed exchange tells its caller, in order: its head, then its whole body or its
/// events one at a time.
#[derive(Debug)]
pub(super) enum Heard {
    /// The status and headers.
    Head {
        /// The status code.
        status: u16,
        /// The headers, as the gateway sent them.
        headers: Vec<(String, String)>,
    },
    /// A body that is no event stream (a refusal, or a gateway that answered whole), read to
    /// its end within the reply bound.
    Body(Vec<u8>),
    /// One server-sent event's data.
    Event(String),
}

/// One part a streamed exchange's thread says.
type Said = Result<Heard, ModelError>;

/// The exchange a caller left, held until it ends.
enum Left {
    /// A whole exchange's thread.
    Whole(JoinHandle<Answer>),
    /// A streamed exchange's thread.
    Streamed(JoinHandle<()>),
}

impl Left {
    /// Whether its thread has ended.
    fn is_finished(&self) -> bool {
        match *self {
            Self::Whole(ref thread) => thread.is_finished(),
            Self::Streamed(ref thread) => thread.is_finished(),
        }
    }
}

/// One client's exchanges: the connections it keeps, and at most the one exchange its caller
/// left, held until it ends. A client is one tenant, route and key, so no connection is shared
/// past them.
#[derive(Default)]
pub(super) struct Exchanges {
    /// The exchange a cancelled caller left running.
    left: Mutex<Option<Left>>,
    /// Built from the first exchange's options; its connections serve every later one.
    kept: OnceLock<Client>,
    /// Applied to the kept client once. An exchange's own options carry no address rule or
    /// lookup, so it keeps the client's and stays on the kept connections.
    dial: Option<Dial>,
}

impl std::fmt::Debug for Exchanges {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The kept client holds the options, and with them the route's key.
        out.debug_struct("Exchanges").finish_non_exhaustive()
    }
}

impl Exchanges {
    /// Exchanges whose kept client dials as `dial` sets its options (larry#510): every
    /// exchange is judged by that rule, on a kept connection too.
    pub(super) fn under(dial: impl Fn(Options) -> Options + Send + Sync + 'static) -> Self {
        Self {
            dial: Some(Box::new(dial)),
            ..Self::default()
        }
    }

    /// Posts `body` as JSON to `url`. With no `cancel` the caller's thread does the exchange;
    /// with one it returns [`ModelError::Cancelled`] within one poll of `cancel` turning true.
    pub(super) fn post(
        &self,
        url: String,
        body: &[u8],
        options: Options,
        cancel: Option<Cancel<'_>>,
    ) -> Answer {
        let (client, options) = self.kept_for(options)?;
        let Some(cancel) = cancel else {
            return send(&client, &url, body, &options);
        };
        self.open(cancel)?;
        let (running, ending) = sync_channel::<()>(0);
        let job = Job {
            client,
            url,
            body: body.to_vec(),
            options,
            running,
        };
        let exchange = spawn(|| job.run())?;
        loop {
            match ending.recv_timeout(CANCEL_POLL) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) if cancel() => {
                    return self.leave(Left::Whole(exchange));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        match exchange.join() {
            Ok(answer) => answer,
            Err(panic) => Err(lost(&crate::panic_text(&*panic))),
        }
    }

    /// Posts `body` as JSON to `url` asking for a streamed answer and hands `heard` each part
    /// as it lands: the head, then the whole body of an answer that is no event stream, or
    /// each event's data. Returns once the answer has ended, `heard` has refused a part, or
    /// [`ModelError::Cancelled`] within one poll of `cancel` turning true, between events too.
    pub(super) fn post_streamed(
        &self,
        url: String,
        body: &[u8],
        options: Options,
        cancel: Option<Cancel<'_>>,
        heard: &mut dyn FnMut(Heard) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        let never = || false;
        let cancel = match cancel {
            Some(cancel) => cancel,
            None => &never,
        };
        let (client, options) = self.kept_for(options)?;
        self.open(cancel)?;
        let (said, hearing) = sync_channel::<Said>(HEARD_BOUND);
        let body = body.to_vec();
        let exchange = spawn(move || stream(&client, &url, &body, &options, &said))?;
        self.hear(exchange, &hearing, cancel, heard)
    }

    /// Takes what a streamed `exchange` says from `hearing` until it ends.
    fn hear(
        &self,
        exchange: JoinHandle<()>,
        hearing: &Receiver<Said>,
        cancel: Cancel<'_>,
        heard: &mut dyn FnMut(Heard) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        loop {
            match hearing.recv_timeout(CANCEL_POLL) {
                Ok(Ok(part)) => {
                    if let Err(refusal) = heard(part) {
                        // The thread stops at its next send, once this receiver is gone.
                        self.held(Left::Streamed(exchange))?;
                        return Err(refusal);
                    }
                    if cancel() {
                        return self.leave(Left::Streamed(exchange));
                    }
                }
                Ok(Err(refusal)) => return joined(exchange).and(Err(refusal)),
                Err(RecvTimeoutError::Disconnected) => return joined(exchange),
                Err(RecvTimeoutError::Timeout) if cancel() => {
                    return self.leave(Left::Streamed(exchange));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// The kept client and `options` on its pool: a call whose pool differs would run on a
    /// one-shot connection.
    fn kept_for(&self, options: Options) -> Result<(Client, Options), ModelError> {
        let pool = PoolConfig::default().max_idle_age(IDLE_AGE);
        let options = options.pool(pool);
        let client = self.client(&options, pool)?;
        Ok((client, options))
    }

    /// Refuses a new exchange while one a caller left is still open, or once `cancel` holds.
    fn open(&self, cancel: Cancel<'_>) -> Result<(), ModelError> {
        if self
            .left()?
            .as_ref()
            .is_some_and(|left| !left.is_finished())
        {
            return Err(ModelError::CallOpen);
        }
        if cancel() {
            return Err(ModelError::Cancelled);
        }
        Ok(())
    }

    /// Leaves `exchange` running, held until it ends, and answers the cancel.
    fn leave<T>(&self, exchange: Left) -> Result<T, ModelError> {
        self.held(exchange)?;
        Err(ModelError::Cancelled)
    }

    /// Holds `exchange` as the one this client's caller left.
    fn held(&self, exchange: Left) -> Result<(), ModelError> {
        *self.left()? = Some(exchange);
        Ok(())
    }

    /// The client every exchange goes through, built on the first one. A clone shares its
    /// connections.
    fn client(&self, options: &Options, pool: PoolConfig) -> Result<Client, ModelError> {
        if let Some(client) = self.kept.get() {
            return Ok(client.clone());
        }
        let own = options.clone();
        let dialled = match self.dial.as_ref() {
            Some(dial) => dial(own),
            None => own,
        };
        let built = Client::with_pool(dialled, pool).map_err(map_transport)?;
        Ok(self.kept.get_or_init(|| built).clone())
    }

    /// The left exchange, under its lock.
    fn left(&self) -> Result<MutexGuard<'_, Option<Left>>, ModelError> {
        self.left.lock().map_err(|cause| lost(&cause))
    }
}

/// Starts `job` on its own named thread.
fn spawn<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<JoinHandle<T>, ModelError> {
    std::thread::Builder::new()
        .name(String::from("larry-model-call"))
        .spawn(job)
        .map_err(|cause| lost(&cause))
}

/// What one exchange's thread owns.
struct Job {
    /// The kept connections it posts on.
    client: Client,
    /// Where it posts.
    url: String,
    /// What it posts.
    body: Vec<u8>,
    /// How it posts.
    options: Options,
    /// Closed once the thread has its answer, or unwinds.
    running: SyncSender<()>,
}

impl Job {
    /// The exchange, on the thread that runs it.
    fn run(self) -> Answer {
        let answer = send(&self.client, &self.url, &self.body, &self.options);
        drop(self.running);
        answer
    }
}

/// One blocking exchange.
fn send(client: &Client, url: &str, body: &[u8], options: &Options) -> Answer {
    client
        .post_with(url, "application/json", body, options)
        .map_err(map_transport)
}

/// One streamed exchange on the thread that runs it: what it hears goes to `said` until the
/// answer ends, fails, or the caller has gone.
fn stream(client: &Client, url: &str, body: &[u8], options: &Options, said: &SyncSender<Said>) {
    let response = match client.post_stream_with(url, "application/json", body, options) {
        Ok(response) => response,
        Err(cause) => {
            tell(said, Err(map_transport(cause)));
            return;
        }
    };
    let status = response.status();
    let events = (200..300).contains(&status) && is_event_stream(&response);
    let head = Heard::Head {
        status,
        headers: response.headers().to_vec(),
    };
    if !tell(said, Ok(head)) {
        return;
    }
    if !events {
        tell(said, whole(response).map(Heard::Body));
        return;
    }
    let mut events = response.into_sse();
    // The first failure is the last thing told: the stream past it is not read.
    while let Some(part) = next(&mut events) {
        match part {
            Ok(event) => {
                if !tell(said, Ok(event)) {
                    return;
                }
            }
            Err(cause) => {
                tell(said, Err(cause));
                return;
            }
        }
    }
}

/// Hands `part` to the caller: `false` once the caller has gone, and the thread stops.
fn tell(said: &SyncSender<Said>, part: Said) -> bool {
    said.send(part).is_ok()
}

/// The next event's data, its failure, or `None` at the stream's clean end.
fn next(events: &mut SseStream) -> Option<Said> {
    match events.next_event() {
        Ok(Some(event)) => Some(Ok(Heard::Event(event.data().to_owned()))),
        Ok(None) => None,
        Err(cause) => Some(Err(map_transport(cause))),
    }
}

/// Whether `response` says its body is a server-sent event stream.
fn is_event_stream(response: &StreamResponse) -> bool {
    response.headers().iter().any(|header| {
        header.0.eq_ignore_ascii_case("content-type")
            && header
                .1
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
    })
}

/// The whole body of `response`, at most [`super::MAX_REPLY_BYTES`].
fn whole(mut response: StreamResponse) -> Result<Vec<u8>, ModelError> {
    let mut body = Vec::new();
    let mut chunk = [0_u8; 8_192];
    while let Some(read) = response
        .body()
        .read_chunk(&mut chunk)
        .map_err(map_transport)?
    {
        let piece = chunk
            .get(..read)
            .ok_or_else(|| lost(&"a read past its buffer"))?;
        if !super::stream::fits(body.len(), piece.len()) {
            return Err(ModelError::Malformed("the reply passed its byte bound"));
        }
        body.extend_from_slice(piece);
    }
    Ok(body)
}

/// Waits for `exchange`, which has said all it will, and names a panic that ended it.
fn joined(exchange: JoinHandle<()>) -> Result<(), ModelError> {
    exchange
        .join()
        .map_err(|panic| lost(&crate::panic_text(&*panic)))
}

/// An exchange this process could not run to an answer.
fn lost(cause: &dyn std::fmt::Display) -> ModelError {
    ModelError::ExchangeLost {
        reason: cause.to_string(),
    }
}

#[cfg(test)]
#[path = "sim_exchange.rs"]
mod sim;
