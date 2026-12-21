//! A cancel ends a model call the gateway holds (larry#522, ADR 0157). Before this a quit waited
//! for the reply or the route's timeout. The gateway here reads a request and holds its reply
//! until the test lets it go, and the cancel turns true only once the gateway has the request,
//! so every run meets the same state: no sleep and no clock decides a result.
//! Requirement: cancellation and bounded resources (RFC 9110 9: an abandoned request may still
//! have been processed, so its cost is counted).

use std::error::Error;
use std::hint::black_box;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::Duration;

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::http::Options;

use super::Exchanges;
use crate::model::{Draft, Kind, Message, ModelClient, ModelConfig, ModelError, Role, Route};

/// The bound a wait that should end at once may take before the test names it.
const PATIENCE: Duration = Duration::from_secs(120);

/// What a sim returns.
type Sim = Result<(), Box<dyn Error>>;

/// One route keeps one connection (larry#692).
#[path = "sim_pool.rs"]
mod pool;

/// What one call on one route costs (larry#692).
#[path = "pool_latency_tests.rs"]
mod latency;

/// Reads one request off `stream`: its head and the body the head declares.
fn read_request(stream: &TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut length = 0_u64;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value
                .trim()
                .parse()
                .map_err(|cause| std::io::Error::new(std::io::ErrorKind::InvalidData, cause))?;
        }
        line.clear();
    }
    std::io::copy(&mut reader.take(length), &mut std::io::sink())?;
    Ok(())
}

/// A gateway for `calls` requests: it counts each one read, holds the first until `release`
/// hears or closes, and answers 200.
fn gateway(
    listener: &TcpListener,
    calls: usize,
    held: &AtomicUsize,
    release: &Receiver<()>,
) -> std::io::Result<()> {
    for call in 0..calls {
        let (mut stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(PATIENCE))?;
        read_request(&stream)?;
        held.fetch_add(1, Ordering::SeqCst);
        if call == 0 && release.recv().is_err() {
            return Ok(());
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}")?;
    }
    Ok(())
}

/// Yields until the exchange `exchanges` holds has ended: its own event, with no clock. One
/// that never ends is stopped by the runner's own time limit.
fn settled(exchanges: &Exchanges) -> Sim {
    while exchanges
        .left()?
        .as_ref()
        .is_some_and(|left| !left.is_finished())
    {
        std::thread::yield_now();
    }
    Ok(())
}

/// The caller is answered while the gateway still holds the reply, sends nothing more until the
/// call it left has ended, and then sends again; a call already cancelled sends nothing.
#[test]
fn sim_a_cancel_answers_while_the_gateway_holds_the_reply() -> Sim {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let held = AtomicUsize::new(0);
    std::thread::scope(|scope| -> Sim {
        let (release, released) = sync_channel::<()>(1);
        let (listener, count) = (&listener, &held);
        let server = scope.spawn(move || gateway(listener, 3, count, &released));
        let exchanges = Exchanges::default();
        let post = |cancel: Option<&dyn Fn() -> bool>| {
            exchanges.post(url.clone(), b"{}", Options::default(), cancel)
        };
        assert_eq!(
            post(Some(&|| true)).map(|reply| reply.status()),
            Err(ModelError::Cancelled)
        );
        let seen = || held.load(Ordering::SeqCst) > 0;
        assert_eq!(
            post(Some(&seen)).map(|reply| reply.status()),
            Err(ModelError::Cancelled),
            "answered while the gateway holds the reply"
        );
        assert_eq!(held.load(Ordering::SeqCst), 1, "one request was sent");
        assert_eq!(
            post(Some(&|| false)).map(|reply| reply.status()),
            Err(ModelError::CallOpen),
            "nothing more is sent while the left call is open"
        );
        release.send(())?;
        settled(&exchanges)?;
        assert_eq!(post(Some(&|| false)).map(|reply| reply.status()), Ok(200));
        assert_eq!(post(None).map(|reply| reply.status()), Ok(200));
        server
            .join()
            .map_err(|panic| crate::panic_text(&*panic))??;
        assert_eq!(
            held.load(Ordering::SeqCst),
            3,
            "no cancelled call was resent"
        );
        Ok(())
    })
}

/// The seeds the lost-exchange sim runs.
const SEEDS: u64 = 32;

/// An exchange this process cannot run to an answer is a typed loss, never a hang and never a
/// send. By seed, either the exchange thread panics while it looks the route's name up
/// (larry#510's seam), so the loss carries the panic's words and the client takes the next
/// call; or the lock over the left exchange is poisoned, so a cancellable call fails closed
/// before a thread starts (CWE-667). The gateway's port sees no connection either way.
#[test]
fn sim_a_lost_exchange_is_typed_and_sends_nothing() -> Sim {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let never = || false;
    for seed in 0..SEEDS {
        let body = vec![b'x'; usize::try_from(seed.wrapping_mul(257) % 4096)?];
        if seed % 2 == 0 {
            let cause = format!("the lookup of seed {seed} panics");
            let said = cause.clone();
            let exchanges = Exchanges::under(move |options| {
                let said = said.clone();
                options.lookup(move |_host| {
                    assert!(black_box(false), "{said}");
                    Ok(Vec::new())
                })
            });
            let url = format!("http://gateway-{seed}.invalid:{port}/v1");
            for attempt in 0..2 {
                let answer = exchanges
                    .post(url.clone(), &body, Options::default(), Some(&never))
                    .map(|reply| reply.status());
                assert!(
                    matches!(&answer, Err(ModelError::ExchangeLost { reason }) if reason.contains(&cause)),
                    "seed {seed} attempt {attempt}: {answer:?}"
                );
            }
        } else {
            let exchanges = Exchanges::default();
            std::thread::scope(|scope| {
                let poisoner = scope.spawn(|| {
                    let held = exchanges.left();
                    assert!(black_box(false), "poisons the lock {}", held.is_ok());
                });
                assert!(
                    poisoner.join().is_err(),
                    "seed {seed}: the lock is poisoned"
                );
            });
            let url = format!("http://127.0.0.1:{port}/v1");
            let answer = exchanges
                .post(url, &body, Options::default(), Some(&never))
                .map(|reply| reply.status());
            assert!(
                matches!(&answer, Err(ModelError::ExchangeLost { reason }) if reason.contains("poisoned")),
                "seed {seed}: {answer:?}"
            );
        }
        assert_eq!(
            listener.accept().map(drop).map_err(|cause| cause.kind()),
            Err(std::io::ErrorKind::WouldBlock),
            "seed {seed}: nothing reached the gateway"
        );
    }
    Ok(())
}

/// The kept client holds the options of the first call, the route's key among them, so what an
/// `Exchanges` prints under `{:?}` is its name alone, for every seeded key (CWE-532).
#[test]
fn sim_exchanges_print_no_route_key() -> Sim {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let held = AtomicUsize::new(0);
    std::thread::scope(|scope| -> Sim {
        let (release, released) = sync_channel::<()>(1);
        release.send(())?;
        let (listener, count) = (&listener, &held);
        let calls = usize::try_from(SEEDS)?;
        let server = scope.spawn(move || gateway(listener, calls, count, &released));
        for seed in 0..SEEDS {
            let key = format!("sk-{:016x}", seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let exchanges = Exchanges::default();
            let options = Options::default().header("Authorization", format!("Bearer {key}"));
            let status = exchanges
                .post(url.clone(), b"{}", options, None)
                .map(|reply| reply.status());
            assert_eq!(status, Ok(200), "seed {seed}: the key rode one call");
            let printed = format!("{exchanges:?}");
            assert_eq!(printed, "Exchanges { .. }", "seed {seed}");
            assert!(!printed.contains(&key), "seed {seed}: {printed}");
            assert_eq!(
                format!("{exchanges:#?}"),
                printed,
                "seed {seed}: the pretty form says no more"
            );
        }
        server
            .join()
            .map_err(|panic| crate::panic_text(&*panic))??;
        Ok(())
    })
}

/// A call cancelled before it is sent costs nothing; one cancelled in flight is counted at its
/// hold, so the next call finds the budget spent and a person's cancel never buys a free call.
#[test]
fn sim_a_call_cancelled_in_flight_is_counted_against_the_budget() -> Sim {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let route = Route::new(&Draft {
        id: "held",
        kind: Kind::OpenAiChat,
        base_url: &base,
        model: "held-model",
        key_env: "LARRY_KEY_HELD",
        temperature: None,
        request_bytes: None,
        residency: None,
        prompt: None,
        describe: "a route the cancel sim drives",
    })?;
    let config = ModelConfig::for_route(&route, &|name: &str| match name {
        "LARRY_KEY_HELD" => Some(String::from("held-key")),
        "LARRY_MODEL_TOKEN_BUDGET" => Some(String::from("1")),
        // A cancelled call settled at zero would let the last send out: it then ends here in
        // seconds, as a failure, and not at the route's two-minute default.
        "LARRY_MODEL_TIMEOUT_MS" => Some(String::from("5000")),
        "LARRY_MODEL_ATTEMPTS" => Some(String::from("1")),
        _ => None,
    })?;
    let held = AtomicUsize::new(0);
    std::thread::scope(|scope| -> Sim {
        let (release, released) = sync_channel::<()>(1);
        let (listener, count) = (&listener, &held);
        let server = scope.spawn(move || gateway(listener, 1, count, &released));
        let client = ModelClient::new(config, Clock::virtual_at(Duration::ZERO), |_| false);
        let request = client.encode(&[Message::new(Role::User, "hold this")]);
        assert_eq!(
            client.send_unless(&request, Some(&|| true)),
            Err(ModelError::Cancelled)
        );
        let seen = || held.load(Ordering::SeqCst) > 0;
        assert_eq!(
            client.send_unless(&request, Some(&seen)),
            Err(ModelError::Cancelled),
            "the first call cost nothing, so this one was admitted"
        );
        assert_eq!(
            client.send(&request),
            Err(ModelError::BudgetExceeded {
                tokens: u64::try_from(request.bytes())?,
                limit: 1,
            })
        );
        release.send(())?;
        server
            .join()
            .map_err(|panic| crate::panic_text(&*panic))??;
        Ok(())
    })
}
