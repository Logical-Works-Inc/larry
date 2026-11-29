//! Seeded simulations of the TLS front's one connection (larry#505): an in-memory client and
//! edge, a virtual clock, and a real TLS handshake between them.
//!
//! Source: RFC 8446 (TLS 1.3 handshake and `close_notify`), CWE-400 (a peer that holds a
//! connection open), CWE-319 (plaintext on a TLS port). Requirement proved: every way a
//! connection can go ends it within its bound, the edge is reached only after a handshake, and
//! the same seed gives the same trace.

use std::convert::Infallible;
use std::future::Future;
use std::io::{self, Read as _, Write as _};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lgwks_bot::kernel::clock::Clock;
use lgwks_bot::rt::io::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream, duplex,
};
use lgwks_bot::rt::net::{TcpListener, TcpStream};
use lgwks_bot::rt::sync::CancellationToken;
use lgwks_bot::rt::task::yield_now;
use lgwks_std::seeded::Seeded;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig};

use super::{Closed, Limits, Tally, relay};
use crate::sim_error::SimError;

#[path = "../../tests/support/pki.rs"]
mod pki;

/// What every simulation returns.
type SimResult = Result<(), SimError>;

/// The seeds each simulation runs.
const SEEDS: u64 = 48;

/// A pipe wide enough that a handshake never waits for room.
const WIDE: usize = 65_536;

/// The server and client settings of one throwaway certificate.
struct Ends {
    /// What the front serves with.
    server: Arc<ServerConfig>,
    /// What the client trusts.
    client: Arc<ClientConfig>,
}

impl Ends {
    /// A fresh certificate, loaded as `larry serve` loads it.
    fn new(label: &str) -> Result<Self, SimError> {
        let dir = crate::executor::sim_tree::scratch(label)?;
        let files = pki::Pki::in_dir(&dir, "pki")?;
        let cert = files.cert.display().to_string();
        let key = files.key.display().to_string();
        let server = crate::serve::tls::load(&|name: &str| match name {
            crate::serve::tls::CERT_VAR => Some(cert.clone()),
            crate::serve::tls::KEY_VAR => Some(key.clone()),
            _ => None,
        })?
        .ok_or(SimError::Missing("the server settings of two set paths"))?;
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from_pem_file(&files.authority)?)?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let client = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            server,
            client: Arc::new(client),
        })
    }
}

/// One connection's two pipes, its clock and its front's stop.
struct Rig {
    /// The client's end.
    near: DuplexStream,
    /// The front's end of the client pipe.
    far: DuplexStream,
    /// The front's end of the edge pipe.
    reach: DuplexStream,
    /// The edge's end.
    edge: DuplexStream,
    /// Time, moved only by the test.
    clock: Clock,
    /// The front's stop.
    stop: CancellationToken,
}

impl Rig {
    /// A fresh connection whose pipes hold `pipe` bytes.
    fn new(pipe: usize) -> Self {
        let (near, far) = duplex(pipe);
        let (reach, edge) = duplex(pipe);
        Self {
            near,
            far,
            reach,
            edge,
            clock: Clock::virtual_at(Duration::ZERO),
            stop: CancellationToken::new(),
        }
    }
}

/// The front's side of one connection whose edge takes it at once.
fn front<'rig>(
    ends: &Ends,
    far: DuplexStream,
    reach: DuplexStream,
    clock: &'rig Clock,
    stop: &'rig CancellationToken,
) -> impl Future<Output = Closed> + 'rig {
    let server = Arc::clone(&ends.server);
    relay(far, async { Ok(reach) }, server, clock, Limits::SERVE, stop)
}

/// A TLS client over one end of an in-memory pipe, or of a loopback socket.
struct Client<P = DuplexStream> {
    /// Its session.
    tls: ClientConnection,
    /// Its side of the pipe.
    pipe: P,
    /// Plaintext received so far.
    got: Vec<u8>,
    /// Whether the server ended the session with `close_notify`.
    notified: bool,
}

impl<P: AsyncRead + AsyncWrite + Unpin> Client<P> {
    /// A client with `config` on `pipe`, naming `localhost`.
    fn new(config: &Arc<ClientConfig>, pipe: P) -> Result<Self, SimError> {
        Ok(Self {
            tls: ClientConnection::new(Arc::clone(config), ServerName::try_from("localhost")?)?,
            pipe,
            got: Vec::new(),
            notified: false,
        })
    }

    /// Sends every record waiting.
    async fn flush(&mut self) -> io::Result<()> {
        let mut records = Vec::new();
        while self.tls.wants_write() {
            self.tls.write_tls(&mut records)?;
        }
        self.pipe.write_all(&records).await
    }

    /// Reads what arrived; false at the end of the pipe.
    async fn pull(&mut self) -> io::Result<bool> {
        let mut chunk = Vec::with_capacity(4096);
        if self.pipe.read_buf(&mut chunk).await? == 0 {
            return Ok(false);
        }
        let mut bytes = chunk.as_slice();
        while !self.notified && !bytes.is_empty() {
            self.tls.read_tls(&mut bytes)?;
            let state = self.tls.process_new_packets().map_err(io::Error::other)?;
            let mut plain = vec![0; state.plaintext_bytes_to_read()];
            self.tls.reader().read_exact(&mut plain)?;
            self.got.append(&mut plain);
            self.notified = state.peer_has_closed();
        }
        Ok(true)
    }

    /// Runs the handshake to its end.
    async fn shake(&mut self) -> io::Result<()> {
        self.meet().await?;
        self.flush().await
    }

    /// Runs the handshake until this side is done, its last flight still unsent.
    async fn meet(&mut self) -> io::Result<()> {
        while self.tls.is_handshaking() {
            self.flush().await?;
            if !self.pull().await? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        Ok(())
    }

    /// Sends `plain` a record at a time.
    async fn send(&mut self, plain: &[u8]) -> io::Result<()> {
        for part in plain.chunks(4096) {
            self.tls.writer().write_all(part)?;
            self.flush().await?;
        }
        Ok(())
    }

    /// Reads until the server ends the pipe.
    async fn drain(&mut self) -> io::Result<()> {
        while self.pull().await? {}
        Ok(())
    }
}

/// Moves `clock` a `step` at a time, letting the other side of a `select!` run in between.
async fn tick(clock: &Clock, step: Duration) -> Result<Infallible, SimError> {
    loop {
        clock.wait_for_waiter().await;
        yield_now().await;
        clock.advance(step)?;
    }
}

/// `relayed` driven to its end by moving `clock`, with the virtual time it ended at.
async fn expire(
    clock: &Clock,
    relayed: impl Future<Output = Closed>,
) -> Result<(Closed, Duration), SimError> {
    let mut relayed = pin!(relayed);
    lgwks_bot::rt::select! {
        biased;
        closed = &mut relayed => Ok((closed, clock.now())),
        stopped = tick(clock, Duration::from_secs(1)) => match stopped? {},
    }
}

/// The polls one connection may take: many times what the widest exchange here needs.
const TURNS: u32 = 100_000;

/// `work`, failed once it has been polled [`TURNS`] times: a front that stops making progress
/// fails its simulation instead of waiting on a clock nothing moves.
async fn within<T>(work: impl Future<Output = Result<T, SimError>>) -> Result<T, SimError> {
    let spent = async {
        for _ in 0..TURNS {
            yield_now().await;
        }
    };
    lgwks_bot::rt::select! {
        biased;
        done = work => done,
        () = spent => Err(SimError::Missing("a connection that keeps making progress")),
    }
}

/// `size` seeded bytes.
fn payload(rng: &mut Seeded, size: usize) -> Result<Vec<u8>, SimError> {
    let mut bytes = Vec::with_capacity(size);
    for _ in 0..size {
        bytes.push(u8::try_from(rng.index(256)?)?);
    }
    Ok(bytes)
}

/// One whole exchange for `seed`: a request up, an answer down, both byte for byte.
async fn exchange(ends: &Ends, seed: u64) -> Result<String, SimError> {
    let mut rng = Seeded::from_seed(seed);
    let pipe = rng.index(4096)?.saturating_add(64);
    let up = rng.index(40_000)?.saturating_add(1);
    let down = rng.index(40_000)?.saturating_add(1);
    let request = payload(&mut rng, up)?;
    let answer = payload(&mut rng, down)?;
    let Rig {
        near,
        far,
        reach,
        mut edge,
        clock,
        stop,
    } = Rig::new(pipe);
    let mut client = Client::new(&ends.client, near)?;
    let relayed = front(ends, far, reach, &clock, &stop);
    let upstream = async {
        client.shake().await?;
        client.send(&request).await?;
        client.drain().await
    };
    let serving = async {
        let mut seen = vec![0; up];
        edge.read_exact(&mut seen).await?;
        edge.write_all(&answer).await?;
        drop(edge);
        io::Result::Ok(seen)
    };
    let (closed, sent, seen) = lgwks_bot::rt::join!(relayed, upstream, serving);
    sent?;
    assert_eq!(seen?, request, "seed {seed}: the edge reads the request");
    assert_eq!(
        client.got, answer,
        "seed {seed}: the client reads the answer"
    );
    assert!(
        client.notified,
        "seed {seed}: the session ends with close_notify"
    );
    assert_eq!(closed, Closed::Done, "seed {seed}: a whole exchange");
    Ok(format!(
        "{seed} {pipe} {up} {down} {closed:?} {}",
        lgwks_std::hash::blake3(&client.got).to_hex()
    ))
}

#[test]
fn sim_both_directions_arrive_whole_and_a_seed_repeats() -> SimResult {
    let ends = Ends::new("larry-front-whole")?;
    lgwks_bot::rt::runtime::block_on(async {
        for seed in 0..SEEDS {
            let first = within(exchange(&ends, seed)).await?;
            let again = within(exchange(&ends, seed)).await?;
            assert_eq!(first, again, "seed {seed}: the same seed, the same trace");
        }
        Ok(())
    })
}

/// A client that writes `opening` and then nothing, never finishing a handshake, on a front
/// that is closing when `closing`.
async fn unshaken(
    ends: &Ends,
    opening: &[u8],
    closing: bool,
) -> Result<(Closed, Duration, bool), SimError> {
    let mut rig = Rig::new(WIDE);
    if closing {
        rig.stop.cancel();
    }
    let reached = AtomicBool::new(false);
    rig.near.write_all(opening).await?;
    let edge = async {
        reached.store(true, Ordering::Relaxed);
        Ok(rig.reach)
    };
    let server = Arc::clone(&ends.server);
    let relayed = relay(rig.far, edge, server, &rig.clock, Limits::SERVE, &rig.stop);
    let (closed, at) = expire(&rig.clock, relayed).await?;
    drop(rig.near);
    Ok((closed, at, reached.load(Ordering::Relaxed)))
}

#[test]
fn sim_a_handshake_that_never_finishes_ends_without_reaching_the_edge() -> SimResult {
    let ends = Ends::new("larry-front-handshake")?;
    let mut hello = Vec::new();
    Client::new(&ends.client, Rig::new(WIDE).near)?
        .tls
        .write_tls(&mut hello)?;
    lgwks_bot::rt::runtime::block_on(async {
        for seed in 0..SEEDS {
            let mut rng = Seeded::from_seed(seed);
            let cut = rng.index(hello.len())?;
            let part = hello
                .get(..cut)
                .ok_or(SimError::Missing("a cut inside the hello"))?;
            let (closed, at, reached) = within(unshaken(&ends, part, false)).await?;
            assert_eq!(
                (closed, reached),
                (Closed::HandshakeTimedOut, false),
                "seed {seed}: {cut} bytes of a ClientHello"
            );
            assert_eq!(at, Limits::SERVE.handshake, "seed {seed}: at its bound");
        }
        let plaintext = b"GET /healthz HTTP/1.1\r\nhost: localhost\r\n\r\n";
        assert_eq!(
            within(unshaken(&ends, plaintext, false)).await?,
            (Closed::HandshakeFailed, Duration::ZERO, false),
            "plaintext on the TLS port is refused at once and never reaches the edge"
        );
        let (closed, _, reached) = within(unshaken(&ends, b"", true)).await?;
        assert_eq!(
            (closed, reached),
            (Closed::Stopped, false),
            "a closing front does not wait for a handshake"
        );
        Ok(())
    })
}

/// What the edge does once the client is through the handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    /// Refuses the connection.
    Refuses,
    /// Never completes the connection.
    Hangs,
    /// Takes the request and never answers.
    Silent,
    /// Answers once and then keeps the connection.
    Keeps,
    /// Takes the request, which the client sends a byte at a time.
    Trickled,
}

/// Lets the other futures of this task run until they wait again.
async fn settle() {
    for _ in 0..16 {
        yield_now().await;
    }
}

/// What the client and edge do on a connection whose edge behaves as `edge`.
async fn act(
    edge: Edge,
    client: &mut Client,
    held: &mut DuplexStream,
    clock: &Clock,
) -> Result<(), SimError> {
    client.shake().await?;
    if edge == Edge::Trickled {
        // A byte every five seconds keeps the connection busy past the answer bound.
        for _ in 0..12 {
            client.send(b"G").await?;
            settle().await;
            clock.advance(Duration::from_secs(5))?;
            settle().await;
        }
    } else {
        client.send(b"GET").await?;
    }
    if edge == Edge::Keeps {
        let mut seen = [0; 3];
        held.read_exact(&mut seen).await?;
        held.write_all(b"200").await?;
    }
    Ok(())
}

/// One connection whose edge behaves as `edge`, ended by its bound.
async fn bounded(ends: &Ends, edge: Edge) -> Result<(Closed, Duration), SimError> {
    let Rig {
        near,
        far,
        reach,
        edge: mut held,
        clock,
        stop,
    } = Rig::new(WIDE);
    let mut client = Client::new(&ends.client, near)?;
    let connect = async move {
        match edge {
            Edge::Refuses => Err(io::Error::from(io::ErrorKind::ConnectionRefused)),
            Edge::Hangs => std::future::pending().await,
            Edge::Silent | Edge::Keeps | Edge::Trickled => Ok(reach),
        }
    };
    let server = Arc::clone(&ends.server);
    let mut relayed = pin!(relay(far, connect, server, &clock, Limits::SERVE, &stop));
    lgwks_bot::rt::select! {
        biased;
        closed = &mut relayed => Ok((closed, clock.now())),
        done = act(edge, &mut client, &mut held, &clock) => {
            done?;
            expire(&clock, relayed).await
        }
    }
}

#[test]
fn sim_every_wait_past_the_handshake_has_its_bound() -> SimResult {
    let ends = Ends::new("larry-front-bounds")?;
    let limits = Limits::SERVE;
    lgwks_bot::rt::runtime::block_on(async {
        for (edge, closed, at) in [
            (Edge::Refuses, Closed::EdgeUnreachable, Duration::ZERO),
            (Edge::Hangs, Closed::EdgeUnreachable, limits.answer),
            (Edge::Silent, Closed::Unanswered, limits.answer),
            (Edge::Keeps, Closed::Idle, limits.idle),
            (Edge::Trickled, Closed::Unanswered, limits.answer),
        ] {
            assert_eq!(
                within(bounded(&ends, edge)).await?,
                (closed, at),
                "an edge that {edge:?}"
            );
        }
        Ok(())
    })
}

#[test]
fn sim_an_answer_from_an_edge_that_stops_reading_is_still_delivered() -> SimResult {
    let ends = Ends::new("larry-front-deaf")?;
    lgwks_bot::rt::runtime::block_on(async {
        for seed in 0..SEEDS {
            let mut rng = Seeded::from_seed(seed);
            let size = rng.index(60_000)?.saturating_add(20_000);
            let upload = payload(&mut rng, size)?;
            let Rig {
                near,
                far,
                reach,
                mut edge,
                clock,
                stop,
            } = Rig::new(1024);
            let mut client = Client::new(&ends.client, near)?;
            let relayed = front(&ends, far, reach, &clock, &stop);
            let client_side = async {
                client.shake().await?;
                // The front may stop taking the upload once the edge is gone.
                let sent = client.send(&upload).await;
                client.drain().await?;
                io::Result::Ok(sent)
            };
            let refusing = async {
                let mut head = [0; 16];
                edge.read_exact(&mut head).await?;
                edge.write_all(b"413 too large").await?;
                drop(edge);
                io::Result::Ok(())
            };
            let (closed, client_side, refused) =
                within(async { Ok(lgwks_bot::rt::join!(relayed, client_side, refusing)) }).await?;
            refused?;
            let sent = client_side?;
            assert_eq!(
                client.got, b"413 too large",
                "seed {seed}: the refusal arrives"
            );
            assert!(client.notified, "seed {seed}: with close_notify");
            assert!(
                matches!(closed, Closed::Done | Closed::Broken),
                "seed {seed}: {closed:?}, upload {sent:?}"
            );
        }
        Ok(())
    })
}

#[test]
fn sim_a_close_notify_sent_with_the_last_flight_ends_the_connection_at_once() -> SimResult {
    let ends = Ends::new("larry-front-hang-up")?;
    lgwks_bot::rt::runtime::block_on(async {
        let Rig {
            near,
            far,
            reach,
            mut edge,
            clock,
            stop,
        } = Rig::new(WIDE);
        let mut client = Client::new(&ends.client, near)?;
        let relayed = front(&ends, far, reach, &clock, &stop);
        let hanging_up = async {
            client.meet().await?;
            client.tls.send_close_notify();
            client.flush().await?;
            client.drain().await
        };
        let serving = async {
            let mut seen = Vec::new();
            edge.read_to_end(&mut seen).await?;
            drop(edge);
            io::Result::Ok(seen)
        };
        let all = async {
            let (closed, hung_up, seen) = lgwks_bot::rt::join!(relayed, hanging_up, serving);
            assert!(hung_up.is_ok(), "the client side ran: {hung_up:?}");
            assert!(
                matches!(seen, Ok(ref seen) if seen.is_empty()),
                "the edge sees an empty request end: {seen:?}"
            );
            closed
        };
        // The driver moves the clock a second for each wait it sees, so a finished exchange
        // ends well short of the answer bound and a dropped close_notify ends on it.
        let (closed, at) = Box::pin(within(expire(&clock, all))).await?;
        assert_eq!(closed, Closed::Done, "ended by the hang-up, at {at:?}");
        assert!(at < Limits::SERVE.answer, "no bound is waited out: {at:?}");
        assert!(client.notified, "the front answers close_notify");
        Ok(())
    })
}

#[test]
fn sim_an_edge_that_does_not_read_stops_the_upload() -> SimResult {
    let ends = Ends::new("larry-front-backpressure")?;
    lgwks_bot::rt::runtime::block_on(async {
        for seed in 0..SEEDS {
            let mut rng = Seeded::from_seed(seed);
            let size = rng.index(100_000)?.saturating_add(100_000);
            let upload = payload(&mut rng, size)?;
            let rig = Rig::new(1024);
            let mut client = Client::new(&ends.client, rig.near)?;
            let relayed = front(&ends, rig.far, rig.reach, &rig.clock, &rig.stop);
            // Held and never read.
            let unread = rig.edge;
            let uploading = async {
                client.shake().await?;
                client.send(&upload).await
            };
            // Far more turns than the front needs to take all of it, were it to.
            let turns = async {
                for _ in 0..20_000 {
                    yield_now().await;
                }
            };
            lgwks_bot::rt::select! {
                biased;
                closed = relayed => assert_eq!(closed, Closed::Done, "seed {seed}: no end is due"),
                sent = uploading => assert!(sent.is_err(), "seed {seed}: {size} bytes were all taken"),
                () = turns => {}
            }
            drop(unread);
        }
        Ok(())
    })
}

#[test]
fn a_stop_aborts_a_connection_that_outlives_the_drain() -> SimResult {
    let ends = Ends::new("larry-front-drain")?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let public = listener.local_addr()?;
    let limits = Limits {
        drain: Duration::from_millis(20),
        ..Limits::SERVE
    };
    lgwks_bot::rt::runtime::block_on(async {
        let edge = TcpListener::bind("127.0.0.1:0").await?;
        let closing = CancellationToken::new();
        let serving = super::serve(
            listener,
            edge.local_addr()?,
            Arc::clone(&ends.server),
            limits,
            closing.clone(),
            |_: &lgwks_std::json::Value| {},
        );
        let held = async {
            let mut client = Client::new(&ends.client, TcpStream::connect(public).await?)?;
            client.shake().await?;
            client.send(b"GET").await?;
            let (mut taken, _) = edge.accept().await?;
            let mut seen = [0; 3];
            taken.read_exact(&mut seen).await?;
            // The edge holds the request: the connection is open when the front closes.
            closing.cancel();
            Ok::<_, SimError>((client, taken))
        };
        // Real sockets have no virtual clock: this bound only turns a stuck front into a failure.
        let wall = Clock::wall();
        let (tally, held) = lgwks_bot::rt::select! {
            biased;
            joined = async { lgwks_bot::rt::join!(serving, held) } => joined,
            () = wall.sleep(Duration::from_secs(10)) => {
                return Err(SimError::Missing("a front that carries the request and stops"));
            }
        };
        let tally = tally?;
        assert_eq!(
            (tally.accepted, tally.broken),
            (1, 1),
            "the open connection is aborted and counted: {tally:?}"
        );
        drop(held?);
        Ok(())
    })
}

#[test]
fn a_certificate_file_of_exactly_the_bound_loads_and_one_byte_more_does_not() -> SimResult {
    let dir = crate::executor::sim_tree::scratch("larry-front-pem-bound")?;
    let files = pki::Pki::in_dir(&dir, "pki")?;
    let chain = std::fs::read(&files.cert)?;
    let key = files.key.display().to_string();
    let padded = files.cert.with_file_name("padded.pem");
    let path = padded.display().to_string();
    let load = || {
        crate::serve::tls::load(&|name: &str| match name {
            crate::serve::tls::CERT_VAR => Some(path.clone()),
            crate::serve::tls::KEY_VAR => Some(key.clone()),
            _ => None,
        })
    };
    for (size, loads) in [(262_144_usize, true), (262_145, false)] {
        // Text before the first armour line is not part of the certificate.
        let mut bytes = vec![b'\n'; size.saturating_sub(chain.len())];
        bytes.extend_from_slice(&chain);
        std::fs::write(&padded, &bytes)?;
        assert_eq!(load().is_ok(), loads, "a certificate file of {size} bytes");
    }
    Ok(())
}

#[test]
fn the_tally_counts_each_ending_under_its_own_name() {
    let mut tally = Tally::default();
    for (times, closed) in [
        (1, Closed::HandshakeFailed),
        (2, Closed::HandshakeTimedOut),
        (3, Closed::Idle),
        (4, Closed::Unanswered),
        (5, Closed::EdgeUnreachable),
        (6, Closed::Broken),
        (7, Closed::Done),
        (8, Closed::Stopped),
    ] {
        for _ in 0..times {
            tally.record(closed);
        }
    }
    assert_eq!(
        tally.line(),
        lgwks_std::json::json!({ "tls": {
            "accepted": 0,
            "accept_failed": 0,
            "handshake_failed": 1,
            "handshake_timed_out": 2,
            "idle": 3,
            "unanswered": 4,
            "edge_unreachable": 5,
            "broken": 6,
        } }),
        "each ending under its own name; a finished or stopped one under none"
    );
}
