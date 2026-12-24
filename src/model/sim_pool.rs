//! One route keeps one connection (larry#692, ADR 0172). Before this every completion built a new
//! agent, so each call paid its own TCP and TLS handshake. The gateway here keeps a connection
//! open, counts the connections and the requests it reads, and can close one without saying so,
//! which RFC 9112 section 9.5 lets a server do at any time. One seed draws the message sizes, the
//! door each call takes and the order two clients call in; nothing here reads a clock (the call
//! times are `pool_latency`'s). Nothing here panics while the gateway is up: a failed check
//! returns, so the gateway always ends.

use std::error::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Duration;

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::http::Options;
use lgwks_std::seeded::Seeded;

use super::{Exchanges, PATIENCE, Sim};
use crate::model::{Message, ModelClient, ModelConfig, ModelError, Role};

/// The calls one run makes on its one route.
pub(super) const CALLS: usize = 100;
/// The most connections one case may close before its gateway's notices are full.
const NOTICES: usize = 128;
/// The reply every request gets.
const REPLY: &str = r#"{"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}"#;

/// What the gateway counted.
#[derive(Debug, Default)]
pub(super) struct Seen {
    /// Connections accepted.
    connections: AtomicUsize,
    /// Requests read.
    requests: AtomicUsize,
}

impl Seen {
    /// The connections accepted so far.
    pub(super) fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// The requests read so far.
    pub(super) fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

/// Reads one request off `reader`; false once the client has closed.
fn one_request(reader: &mut BufReader<TcpStream>) -> std::io::Result<bool> {
    let mut length = 0_u64;
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(false);
    }
    while line.len() > 2 {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value
                .trim()
                .parse()
                .map_err(|cause| std::io::Error::new(std::io::ErrorKind::InvalidData, cause))?;
        }
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(false);
        }
    }
    std::io::copy(&mut reader.take(length), &mut std::io::sink())?;
    Ok(true)
}

/// Answers up to `most` requests on `stream`, keeping it open between them, then closes it
/// without a `Connection: close` and says so on `closed`.
fn answer(
    mut stream: TcpStream,
    seen: &Seen,
    most: usize,
    closed: &SyncSender<()>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    for _ in 0..most {
        if !one_request(&mut reader)? {
            return Ok(());
        }
        seen.requests.fetch_add(1, Ordering::SeqCst);
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{REPLY}",
            REPLY.len()
        );
        stream.write_all(head.as_bytes())?;
    }
    stream.shutdown(Shutdown::Both)?;
    drop((reader, stream));
    closed.try_send(()).map_err(std::io::Error::other)
}

/// Runs `drive` against a keep-alive gateway that counts into `seen` and closes each connection
/// after `most` answers. `drive` gets the base URL and the notices of closed connections; it
/// drops its clients before it returns, which ends the connections still open.
pub(super) fn gateway(
    most: usize,
    seen: &Seen,
    drive: impl FnOnce(&str, &Receiver<()>) -> Sim,
) -> Sim {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let done = AtomicBool::new(false);
    let (closed, notices) = sync_channel::<()>(NOTICES);
    std::thread::scope(|scope| -> Sim {
        let (done, listener) = (&done, &listener);
        let server = scope.spawn(move || -> std::io::Result<()> {
            std::thread::scope(|connections| {
                let mut open = Vec::new();
                loop {
                    let (stream, _) = listener.accept()?;
                    if done.load(Ordering::SeqCst) {
                        break;
                    }
                    seen.connections.fetch_add(1, Ordering::SeqCst);
                    let closed = closed.clone();
                    open.push(connections.spawn(move || answer(stream, seen, most, &closed)));
                }
                for connection in open {
                    connection
                        .join()
                        .map_err(|panic| std::io::Error::other(crate::panic_text(&*panic)))??;
                }
                Ok(())
            })
        });
        let driven = drive(&format!("http://{address}/v1"), &notices);
        done.store(true, Ordering::SeqCst);
        drop(TcpStream::connect(address)?);
        server
            .join()
            .map_err(|panic| crate::panic_text(&*panic))??;
        driven
    })
}

/// One client of the environment route at `base`, with one attempt a call.
pub(super) fn client(base: &str) -> Result<ModelClient, ModelError> {
    let config = ModelConfig::from_env(|name: &str| match name {
        "LARRY_MODEL_URL" => Some(base.to_owned()),
        "LARRY_MODEL" => Some(String::from("pooled-model")),
        "LARRY_MODEL_KEY" => Some(String::from("pooled-key")),
        "LARRY_MODEL_ATTEMPTS" => Some(String::from("1")),
        _ => None,
    })?;
    Ok(ModelClient::new(
        config,
        Clock::virtual_at(Duration::ZERO),
        |_| false,
    ))
}

/// One completion through the door the seed picks: a brief's send, or a session's, which a cancel
/// can leave and so runs on its own thread.
pub(super) fn call(client: &ModelClient, seeded: &mut Seeded) -> Sim {
    let size = usize::try_from(seeded.below(4_096)?)?;
    let turn = [Message::new(Role::User, "a".repeat(size.saturating_add(1)))];
    let reply = if seeded.below(2)? == 0 {
        client.complete(&turn)?
    } else {
        let never = || false;
        client.send_unless(&client.encode(&turn), Some(&never))?
    };
    if reply.content() != "done" {
        return Err(format!("an unexpected reply: {}", reply.content()).into());
    }
    Ok(())
}

/// Many calls on one route open one connection. The failure before: one per call.
#[test]
fn sim_one_route_keeps_one_connection_over_many_calls() -> Sim {
    let seen = Seen::default();
    gateway(usize::MAX, &seen, |base, _| {
        let client = client(base)?;
        let mut seeded = Seeded::from_seed(692);
        for _ in 0..CALLS {
            call(&client, &mut seeded)?;
        }
        Ok(())
    })?;
    assert_eq!(
        seen.requests(),
        CALLS,
        "every call reached the gateway once"
    );
    assert_eq!(seen.connections(), 1, "one route, one connection");
    Ok(())
}

/// A client is one tenant, one route and one key, so two clients never share a connection, in
/// whatever order they call.
#[test]
fn sim_two_clients_never_share_a_connection() -> Sim {
    for seed in 0..16_u64 {
        let seen = Seen::default();
        gateway(usize::MAX, &seen, |base, _| {
            let pair = [client(base)?, client(base)?];
            let mut seeded = Seeded::from_seed(seed);
            // Each client calls first once, so both are connected whatever the seed draws.
            for one in &pair {
                call(one, &mut seeded)?;
            }
            for _ in 0..6 {
                let picked = usize::try_from(seeded.below(2)?)?;
                call(pair.get(picked).ok_or("one of two clients")?, &mut seeded)?;
            }
            Ok(())
        })?;
        assert_eq!(seen.requests(), 8, "seed {seed}");
        assert_eq!(
            seen.connections(),
            2,
            "seed {seed}: one connection per client"
        );
    }
    Ok(())
}

/// A route's address rule (larry#510) is set on the kept client once, so a judged route keeps
/// one connection too, and every call is still judged: once the verdict turns, the next call is
/// refused with nothing sent. A rule built anew for each call, as a closure is, would put every
/// call on its own connection.
#[test]
fn sim_a_judged_route_keeps_one_connection_and_is_judged_on_every_call() -> Sim {
    for seed in 0..16_u64 {
        let mut seeded = Seeded::from_seed(seed);
        let admitted = usize::try_from(seeded.below(6)?)?.saturating_add(2);
        let seen = Seen::default();
        gateway(usize::MAX, &seen, |base, _| {
            let verdict = Arc::new(AtomicBool::new(true));
            let rule = Arc::clone(&verdict);
            let exchanges = Exchanges::under(move |options| {
                let rule = Arc::clone(&rule);
                options.address_rule(move |_| rule.load(Ordering::SeqCst))
            });
            let post = || exchanges.post(format!("{base}/judged"), b"{}", Options::default(), None);
            for made in 0..admitted {
                let status = post()?.status();
                if status != 200 {
                    return Err(format!("seed {seed}: call {made} got {status}").into());
                }
            }
            verdict.store(false, Ordering::SeqCst);
            match post() {
                Err(ModelError::Destination(_)) => Ok(()),
                other => Err(format!("seed {seed}: the turned verdict gave {other:?}").into()),
            }
        })?;
        assert_eq!(
            seen.requests(),
            admitted,
            "seed {seed}: the refused call sent nothing"
        );
        assert_eq!(
            seen.connections(),
            1,
            "seed {seed}: one connection while admitted"
        );
    }
    Ok(())
}

/// [`call`] as the first one after a close; true when it had to be made again. The notice says that
/// the gateway closed, not that this side has seen it: Windows can deliver the close later, and a
/// call in between writes to a closed socket and fails (larry#1081). Such a call is made again here
/// once. Larry itself never repeats it: a cut connection may have spent tokens. No Unix run has shown
/// the race, so there a failure is a failure.
fn call_after_close(client: &ModelClient, seeded: &mut Seeded) -> Result<bool, Box<dyn Error>> {
    match call(client, seeded) {
        Ok(()) => Ok(false),
        Err(cut)
            if cfg!(windows)
                && matches!(
                    cut.downcast_ref::<ModelError>(),
                    Some(ModelError::Transport(_))
                ) =>
        {
            call(client, seeded).map(|()| true)
        }
        Err(failed) => Err(failed),
    }
}

/// A server may close a kept connection without saying so. The client looks before it reuses the
/// socket and opens another, so nothing is sent twice and the next call succeeds, unless the close
/// is still on its way ([`call_after_close`]). A client that never saw a close would lose every
/// such call, so not all of them may need a second one.
#[test]
fn sim_a_connection_the_gateway_closed_is_replaced() -> Sim {
    let (mut after_close, mut remade) = (0_usize, 0_usize);
    for seed in 0..16_u64 {
        let mut seeded = Seeded::from_seed(seed);
        let most = usize::try_from(seeded.below(4)?)?.saturating_add(1);
        let calls = 12_usize;
        let seen = Seen::default();
        gateway(most, &seen, |base, closed| {
            let client = client(base)?;
            for made in 1..=calls {
                if made > 1 && (made - 1).is_multiple_of(most) {
                    after_close = after_close.saturating_add(1);
                    if call_after_close(&client, &mut seeded)? {
                        remade = remade.saturating_add(1);
                    }
                } else {
                    call(&client, &mut seeded)?;
                }
                if made.is_multiple_of(most) {
                    // Checked before the wait: a client that opens a connection per call
                    // never fills one, so its close would never come.
                    let opened = seen.connections();
                    if opened != made.div_ceil(most) {
                        return Err(format!(
                            "seed {seed}: {opened} connections after {made} calls, {most} each"
                        )
                        .into());
                    }
                    closed.recv_timeout(PATIENCE)?;
                }
            }
            Ok(())
        })?;
        assert_eq!(
            seen.requests(),
            calls,
            "seed {seed}: no request was sent twice"
        );
        assert_eq!(
            seen.connections(),
            calls.div_ceil(most),
            "seed {seed}: a new connection only after a close ({most} answers each)"
        );
    }
    assert!(
        remade < after_close,
        "the client saw none of {after_close} closes before it reused the connection"
    );
    Ok(())
}
