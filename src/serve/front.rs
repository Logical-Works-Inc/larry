//! The TLS front of `larry serve` (larry#505, ADR 0192).
//!
//! The estate edge takes a plain listener, so with a certificate the edge listens on a loopback
//! port of its own and this front takes the public port: it ends TLS and carries the bytes to the
//! edge and back. Every connection is bounded by [`Limits`], owned by one set, and gone when the
//! front returns. Time is read from a declared clock, so a simulation drives every bound.

use std::future::Future;
use std::io::{self, Read as _, Write as _};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use lgwks_bot::kernel::clock::Clock;
use lgwks_bot::rt::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, split};
use lgwks_bot::rt::net::{TcpListener, TcpStream};
use lgwks_bot::rt::sync::CancellationToken;
use lgwks_bot::rt::task::JoinSet;
use lgwks_bot::rt::time::timeout;
use rustls::{ServerConfig, ServerConnection};

#[cfg(test)]
#[path = "sim_front.rs"]
mod sim_front;

/// Bytes read from either side at a time.
const CHUNK: usize = 16_384;

/// The wait after an accept the system refused, so a full descriptor table does not spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// What bounds the front.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// Connections held at once; the next waits in the accept queue.
    connections: usize,
    /// From accept to a finished handshake.
    handshake: Duration,
    /// From a finished handshake, or a request's first byte, to the edge's first answer byte.
    answer: Duration,
    /// With no byte moved either way.
    idle: Duration,
    /// What open connections get to finish once the front is closing.
    drain: Duration,
}

impl Limits {
    /// The bounds `larry serve` runs with. A connection holds three descriptors, so 256 stay
    /// under a 1,024 descriptor limit.
    pub(super) const SERVE: Self = Self {
        connections: 256,
        handshake: Duration::from_secs(10),
        answer: Duration::from_secs(30),
        idle: Duration::from_secs(60),
        drain: Duration::from_secs(5),
    };
}

/// How one connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closed {
    /// The edge closed after its answers and they reached the client.
    Done,
    /// The front closed it while it was still shaking hands.
    Stopped,
    /// The bytes were not a TLS handshake this server accepts.
    HandshakeFailed,
    /// The handshake outlived its bound.
    HandshakeTimedOut,
    /// No byte moved for the idle bound.
    Idle,
    /// A request outlived its bound with no answer.
    Unanswered,
    /// The edge did not take the connection.
    EdgeUnreachable,
    /// Either side failed mid-connection.
    Broken,
}

/// How the connections of one run ended, printed once when it stops.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Tally {
    /// Connections accepted.
    accepted: u64,
    /// Accepts the system refused.
    accept_failed: u64,
    /// See [`Closed::HandshakeFailed`].
    handshake_failed: u64,
    /// See [`Closed::HandshakeTimedOut`].
    handshake_timed_out: u64,
    /// See [`Closed::Idle`].
    idle: u64,
    /// See [`Closed::Unanswered`].
    unanswered: u64,
    /// See [`Closed::EdgeUnreachable`].
    edge_unreachable: u64,
    /// See [`Closed::Broken`].
    broken: u64,
}

impl Tally {
    /// Counts one ended connection.
    fn record(&mut self, closed: Closed) {
        let slot = match closed {
            Closed::Done | Closed::Stopped => return,
            Closed::HandshakeFailed => &mut self.handshake_failed,
            Closed::HandshakeTimedOut => &mut self.handshake_timed_out,
            Closed::Idle => &mut self.idle,
            Closed::Unanswered => &mut self.unanswered,
            Closed::EdgeUnreachable => &mut self.edge_unreachable,
            Closed::Broken => &mut self.broken,
        };
        *slot = slot.saturating_add(1);
    }

    /// The one line a stopping front prints.
    pub(super) fn line(&self) -> lgwks_std::json::Value {
        lgwks_std::json::json!({ "tls": {
            "accepted": self.accepted,
            "accept_failed": self.accept_failed,
            "handshake_failed": self.handshake_failed,
            "handshake_timed_out": self.handshake_timed_out,
            "idle": self.idle,
            "unanswered": self.unanswered,
            "edge_unreachable": self.edge_unreachable,
            "broken": self.broken,
        } })
    }
}

/// Records why a connection ended as it did, and says how it ended.
fn failed(closed: Closed, cause: &dyn std::fmt::Display) -> Closed {
    lgwks_std::trace::debug!(error = %cause, ?closed, "serve: a TLS connection ended early");
    closed
}

/// How a joined connection task ended; one that did not return is broken.
fn ended<E: std::fmt::Display>(joined: Result<Closed, E>) -> Closed {
    match joined {
        Ok(closed) => closed,
        Err(cause) => failed(Closed::Broken, &cause),
    }
}

/// Takes `listener`'s connections and carries each to the plaintext `edge` until `closing`, then
/// lets the open ones finish for [`Limits::drain`] and aborts the rest. Each refused accept is
/// `said` as one line.
///
/// # Errors
///
/// The system's refusal to drive the listener.
pub(super) async fn serve(
    listener: std::net::TcpListener,
    edge: SocketAddr,
    config: Arc<ServerConfig>,
    limits: Limits,
    closing: CancellationToken,
    said: impl Fn(&lgwks_std::json::Value),
) -> io::Result<Tally> {
    listener.set_nonblocking(true)?;
    let listener = TcpListener::from_std(listener)?;
    let clock = Clock::wall();
    let mut tally = Tally::default();
    let mut connections = JoinSet::new();
    loop {
        lgwks_bot::rt::select! {
            // In order, never drawn at random, so a seeded run repeats.
            biased;
            () = closing.cancelled() => break,
            Some(joined) = connections.join_next(), if !connections.is_empty() => {
                tally.record(ended(joined));
            }
            accepted = listener.accept(), if connections.len() < limits.connections => match accepted {
                Ok((client, _)) => {
                    tally.accepted = tally.accepted.saturating_add(1);
                    let config = Arc::clone(&config);
                    let (clock, closing) = (clock.clone(), closing.clone());
                    connections.spawn(async move {
                        connection(client, edge, config, &clock, limits, &closing).await
                    });
                }
                Err(cause) => {
                    tally.accept_failed = tally.accept_failed.saturating_add(1);
                    let line = lgwks_std::json::json!({ "tls_accept_failed": cause.to_string() });
                    said(&line);
                    clock.sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
    drop(listener);
    let drained = timeout(limits.drain, async {
        while let Some(joined) = connections.join_next().await {
            tally.record(ended(joined));
        }
    })
    .await;
    if drained.is_err() {
        connections.abort_all();
        while let Some(joined) = connections.join_next().await {
            tally.record(ended(joined));
        }
    }
    Ok(tally)
}

/// One accepted socket carried to the edge.
async fn connection(
    client: TcpStream,
    edge: SocketAddr,
    config: Arc<ServerConfig>,
    clock: &Clock,
    limits: Limits,
    stop: &CancellationToken,
) -> Closed {
    if let Err(cause) = client.set_nodelay(true) {
        return failed(Closed::Broken, &cause);
    }
    let reach = async move {
        let stream = TcpStream::connect(edge).await?;
        stream.set_nodelay(true)?;
        Ok(stream)
    };
    relay(client, reach, config, clock, limits, stop).await
}

/// Shakes hands with `client`, only then reaches the edge, and carries bytes between them.
async fn relay<C, E>(
    client: C,
    edge: impl Future<Output = io::Result<E>>,
    config: Arc<ServerConfig>,
    clock: &Clock,
    limits: Limits,
    stop: &CancellationToken,
) -> Closed
where
    C: AsyncRead + AsyncWrite,
    E: AsyncRead + AsyncWrite,
{
    let mut tls = match ServerConnection::new(config) {
        Ok(tls) => tls,
        Err(cause) => return failed(Closed::HandshakeFailed, &cause),
    };
    let (mut from_client, mut to_client) = split(client);
    let mut request = Vec::new();
    let hung_up = lgwks_bot::rt::select! {
        biased;
        shaken = handshake(&mut tls, &mut from_client, &mut to_client, &mut request) => {
            match shaken {
                Ok(hung_up) => hung_up,
                Err(cause) => return failed(Closed::HandshakeFailed, &cause),
            }
        }
        () = clock.sleep(limits.handshake) => return Closed::HandshakeTimedOut,
        () = stop.cancelled() => return Closed::Stopped,
    };
    let reached = lgwks_bot::rt::select! {
        biased;
        reached = edge => reached,
        () = clock.sleep(limits.answer) => return Closed::EdgeUnreachable,
    };
    let edge = match reached {
        Ok(edge) => edge,
        Err(cause) => return failed(Closed::EdgeUnreachable, &cause),
    };
    let client = (from_client, to_client);
    match pump(&mut tls, client, edge, (request, hung_up), clock, limits).await {
        Ok(closed) => closed,
        Err(cause) => failed(Closed::Broken, &cause),
    }
}

/// Runs the handshake until the client's flight completes it, keeping any request bytes that
/// arrived with that flight, and says whether the client also ended its side in it. What the
/// server still has to say, such as session tickets, is left to the pump, which sends while it
/// reads, so a client that is already uploading is never waited on.
async fn handshake(
    tls: &mut ServerConnection,
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    request: &mut Vec<u8>,
) -> io::Result<bool> {
    let mut chunk = Vec::with_capacity(CHUNK);
    loop {
        flush(tls, to).await?;
        chunk.clear();
        if from.read_buf(&mut chunk).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let hung_up = match feed(tls, &chunk, request) {
            Ok(closed) => closed,
            Err(cause) => {
                // The alert saying why is sent before the connection is dropped.
                flush(tls, to).await?;
                return Err(cause);
            }
        };
        if !tls.is_handshaking() {
            return Ok(hung_up);
        }
    }
}

/// Sends every TLS record waiting to be sent.
async fn flush(tls: &mut ServerConnection, to: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
    let mut records = Vec::new();
    while tls.wants_write() {
        tls.write_tls(&mut records)?;
    }
    to.write_all(&records).await?;
    to.flush().await
}

/// Takes `bytes` from the client, appending their plaintext to `request`. True once the client
/// has closed its side of the session.
fn feed(tls: &mut ServerConnection, mut bytes: &[u8], request: &mut Vec<u8>) -> io::Result<bool> {
    let mut closed = false;
    while !closed && !bytes.is_empty() {
        if tls.read_tls(&mut bytes)? == 0 {
            return Err(io::Error::other("TLS input was refused"));
        }
        let state = tls.process_new_packets().map_err(io::Error::other)?;
        let mut plain = vec![0; state.plaintext_bytes_to_read()];
        tls.reader().read_exact(&mut plain)?;
        request.append(&mut plain);
        closed = state.peer_has_closed();
    }
    Ok(closed)
}

/// Carries plaintext to the edge and TLS records to the client, reading from a side only once
/// what it last sent is gone, so neither side's buffer grows past one read.
async fn pump<C, E>(
    tls: &mut ServerConnection,
    client: (C, impl AsyncWrite + Unpin),
    edge: E,
    (mut request, hung_up): (Vec<u8>, bool),
    clock: &Clock,
    limits: Limits,
) -> io::Result<Closed>
where
    C: AsyncRead + Unpin,
    E: AsyncRead + AsyncWrite,
{
    let (mut from_client, mut to_client) = client;
    let (mut from_edge, mut to_edge) = split(edge);
    let mut records = Vec::new();
    let (mut upload, mut download) = (Vec::with_capacity(CHUNK), Vec::with_capacity(CHUNK));
    let (mut client_open, mut edge_open, mut edge_hears) = (!hung_up, true, true);
    let mut closed = Closed::Done;
    let mut moved = clock.now();
    let mut asked = Some(moved);
    loop {
        if records.is_empty() {
            while tls.wants_write() {
                tls.write_tls(&mut records)?;
            }
        }
        if !edge_open && records.is_empty() {
            to_client.shutdown().await?;
            return Ok(closed);
        }
        if !client_open && edge_hears && request.is_empty() {
            edge_hears = false;
            to_edge.shutdown().await?;
        }
        let idle_at = moved.saturating_add(limits.idle);
        let answer_at = asked.map(|since: Duration| since.saturating_add(limits.answer));
        let (due, late) = match answer_at {
            Some(answer_at) if answer_at < idle_at => (answer_at, Closed::Unanswered),
            Some(_) | None => (idle_at, Closed::Idle),
        };
        upload.clear();
        download.clear();
        lgwks_bot::rt::select! {
            // Sends before reads, so no side is read while what it was sent waits.
            biased;
            sent = to_client.write(&records), if !records.is_empty() => {
                let sent = sent?;
                if sent == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                records.drain(..sent);
            }
            sent = to_edge.write(&request), if edge_hears && !request.is_empty() => {
                // An edge that stops reading, as after refusing a request, still has its answer
                // carried back, and the connection is counted broken.
                let taken = match sent {
                    Ok(sent) => sent,
                    Err(cause) => {
                        failed(Closed::Broken, &cause);
                        0
                    }
                };
                if taken == 0 {
                    request.clear();
                    (client_open, edge_hears, closed) = (false, false, Closed::Broken);
                } else {
                    request.drain(..taken);
                }
            }
            read = from_client.read_buf(&mut upload), if client_open && request.is_empty() => {
                if read? == 0 || feed(tls, &upload, &mut request)? {
                    client_open = false;
                }
                if asked.is_none() && !request.is_empty() {
                    asked = Some(clock.now());
                }
            }
            read = from_edge.read_buf(&mut download), if edge_open && records.is_empty() => {
                if read? == 0 {
                    edge_open = false;
                    tls.send_close_notify();
                } else {
                    tls.writer().write_all(&download)?;
                    asked = None;
                }
            }
            () = clock.sleep(due.saturating_sub(clock.now())) => return Ok(late),
        }
        moved = clock.now();
    }
}
