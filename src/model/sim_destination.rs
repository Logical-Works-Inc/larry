//! The address a model call connects to, driven through the real client with seeded name
//! answers (larry#510). Source: CWE-918 and DNS rebinding. Requirement proved: a judged client
//! opens no socket to an inward answer, the judged answer is the dialled one, and a table never
//! moves a plaintext route off this host. No test resolves a public name or leaves loopback.

use std::error::Error;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::seeded::Seeded;

use lgwks_std::http::Options;

use super::{Dialling, Lookup, table};
use crate::model::config::sim_route_config;
use crate::model::route_transport::is_public_address;
use crate::model::{Completion, Message, ModelClient, ModelConfig, ModelError, Role, RouteError};

/// The name every simulated route is written with.
const HOST: &str = "gateway.example";
/// Answers a judged client must refuse, one for each way an address points inward.
const INWARD: [&str; 8] = [
    "127.0.0.1",
    "169.254.169.254",
    "10.0.0.1",
    "100.64.0.1",
    "::1",
    "fd00::1",
    "::ffff:127.0.0.1",
    "0.0.0.0",
];
/// Public answers, only ever seen beside an inward one, so none is dialled.
const PUBLIC: [&str; 3] = ["1.1.1.1", "8.8.8.8", "2606:4700:4700::1111"];

/// The configuration of a stored route to `url`, with `LARRY_MODEL_RESOLVE` set to `resolve`.
fn config(url: &str, resolve: &str) -> Result<ModelConfig, ModelError> {
    sim_route_config(url, None, |name| match name {
        "LARRY_MODEL_TIMEOUT_MS" => Some(String::from("5000")),
        "LARRY_MODEL_RESOLVE" => Some(String::from(resolve)),
        _ => None,
    })
}

/// One completion through a client over `config`.
fn complete(config: ModelConfig) -> Result<Completion, ModelError> {
    ModelClient::new(config, Clock::virtual_at(Duration::ZERO), |_| false)
        .complete(&[Message::new(Role::User, "dial")])
}

/// The refusal a judged client gives an inward answer.
fn refused() -> ModelError {
    ModelError::Destination(Box::new(RouteError::ResolvesPrivate {
        host: String::from(HOST),
    }))
}

/// A listener on loopback that nothing may reach.
fn untouched() -> Result<TcpListener, std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Whether no connection ever reached `listener`.
fn no_connection(listener: &TcpListener) -> bool {
    matches!(listener.accept(), Err(ref cause) if cause.kind() == std::io::ErrorKind::WouldBlock)
}

/// Runs `call` beside a server that drops its first connection, and says whether that first
/// connection was the call's. The marker dialled afterwards releases a server nothing reached.
fn dialled(
    listener: &TcpListener,
    call: impl FnOnce() -> Result<Completion, ModelError>,
) -> Result<(bool, Result<Completion, ModelError>), Box<dyn Error>> {
    std::thread::scope(|scope| {
        let server = scope.spawn(|| listener.accept().map(|(_, peer)| peer));
        let outcome = call();
        let marker = TcpStream::connect(listener.local_addr()?)?;
        let first: SocketAddr = match server.join() {
            Ok(peer) => peer?,
            Err(_) => return Err("the server thread ended early".into()),
        };
        Ok((first != marker.local_addr()?, outcome))
    })
}

#[test]
fn a_rebinding_host_is_refused_at_connect() -> Result<(), Box<dyn Error>> {
    let listener = untouched()?;
    let url = format!("https://{HOST}:{}/v1", listener.local_addr()?.port());
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&asked);
    // Public the first time the name is asked, loopback ever after.
    let rebinding: Lookup = Arc::new(move |_host: &str| {
        let answer = match seen.fetch_add(1, Ordering::SeqCst) {
            0 => PUBLIC[0],
            _ => INWARD[0],
        };
        answer
            .parse::<IpAddr>()
            .map(|address| vec![address])
            .map_err(std::io::Error::other)
    });
    // The check any caller could make before the dial passes.
    assert!(
        rebinding(HOST)?.into_iter().all(is_public_address),
        "the first answer is public"
    );
    let judged = config(&url, "")?
        .answering(Arc::clone(&rebinding))
        .public_only(true);
    assert_eq!(complete(judged), Err(refused()), "the dial is refused");
    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "one lookup for the call: nothing resolves again between the verdict and the dial"
    );
    assert!(no_connection(&listener), "loopback got no connection");
    Ok(())
}

#[test]
fn sim_every_inward_answer_is_refused_before_a_dial() -> Result<(), Box<dyn Error>> {
    let listener = untouched()?;
    let url = format!("https://{HOST}:{}/v1", listener.local_addr()?.port());
    for address in PUBLIC {
        assert!(is_public_address(address.parse()?), "{address} is public");
    }
    for seed in 0..256_u64 {
        let mut stream = Seeded::from_seed(seed);
        let mut answers: Vec<&str> = Vec::new();
        for _ in 0..stream.below(3)? {
            let pick = usize::try_from(stream.below(3)?)?;
            answers.push(PUBLIC.get(pick).copied().ok_or("public pick")?);
        }
        let inward = usize::try_from(stream.below(8)?)?;
        let places = u64::try_from(answers.len())?.saturating_add(1);
        let place = usize::try_from(stream.below(places)?)?;
        answers.insert(place, INWARD.get(inward).copied().ok_or("inward pick")?);
        let resolve = answers
            .iter()
            .map(|address| format!("{HOST}={address}"))
            .collect::<Vec<_>>()
            .join(",");
        let judged = config(&url, &resolve)?.public_only(true);
        assert_eq!(complete(judged), Err(refused()), "seed {seed}: {resolve}");
    }
    assert!(no_connection(&listener), "no seed opened a socket");
    Ok(())
}

#[test]
fn sim_an_unjudged_client_dials_what_the_table_answers() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("https://{HOST}:{}/v1", listener.local_addr()?.port());
    let unjudged = config(&url, &format!("{HOST}=127.0.0.1"))?;
    let (reached, outcome) = dialled(&listener, || complete(unjudged))?;
    assert!(reached, "the answered address was dialled: {outcome:?}");
    assert!(
        matches!(outcome, Err(ModelError::Transport(_) | ModelError::Timeout)),
        "the dropped handshake is a transport failure: {outcome:?}"
    );
    Ok(())
}

#[test]
fn sim_a_table_never_answers_a_plaintext_route() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://localhost:{}/v1", listener.local_addr()?.port());
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&asked);
    let elsewhere: Lookup = Arc::new(move |_host: &str| {
        seen.fetch_add(1, Ordering::SeqCst);
        Err(std::io::Error::other("a plaintext name was looked up"))
    });
    let plain = config(&url, "")?.answering(elsewhere);
    let (reached, outcome) = dialled(&listener, || complete(plain))?;
    assert!(reached, "the system resolver reached loopback: {outcome:?}");
    assert_eq!(asked.load(Ordering::SeqCst), 0, "the table was not asked");
    Ok(())
}

/// lgwks_std 6 dials direct unless asked (crates#1169, ADR 0110 there): a call nothing judges
/// still leaves through the operator's proxy, and a judged or table-answered https call never
/// does, because a proxy resolves the name itself (larry#930).
#[test]
fn sim_the_environment_proxy_applies_only_where_nothing_judges_the_dial()
-> Result<(), Box<dyn Error>> {
    let proxied = |dialling: &Dialling, url: &str| {
        format!("{:?}", dialling.applied(url, Options::default())).contains("Environment")
    };
    let free = Dialling::answered_by(None);
    let mut judged = Dialling::answered_by(None);
    judged.require_public(true);
    let answered = Dialling::answered_by(Some(table("gateway.example=1.1.1.1")?));
    for url in ["https://gateway.example/v1", "http://localhost:8080/v1"] {
        assert!(
            proxied(&free, url),
            "{url}: an unjudged call takes the proxy"
        );
        assert!(!proxied(&judged, url), "{url}: a judged call never does");
    }
    assert!(
        !proxied(&answered, "https://gateway.example/v1"),
        "a table-answered https call takes no proxy"
    );
    assert!(
        proxied(&answered, "http://localhost:8080/v1"),
        "a table never answers plaintext, so that call is unjudged"
    );
    Ok(())
}

#[test]
fn sim_the_resolve_table_answers_its_names_and_refuses_damage() -> Result<(), Box<dyn Error>> {
    let lookup = table("a.example=1.1.1.1,A.Example=::1,b.example=10.0.0.1")?;
    assert_eq!(
        lookup("a.EXAMPLE")?,
        ["1.1.1.1".parse::<IpAddr>()?, "::1".parse::<IpAddr>()?],
        "a repeated name answers every address"
    );
    assert_eq!(lookup("b.example")?, ["10.0.0.1".parse::<IpAddr>()?]);
    assert_eq!(
        lookup("c.example").map_err(|cause| cause.kind()),
        Err(std::io::ErrorKind::NotFound),
        "a name the table lacks does not resolve"
    );
    let full = vec!["a=1.1.1.1"; 64].join(",");
    assert!(table(&full).is_ok(), "the bound is admitted");
    let over = vec!["a=1.1.1.1"; 65].join(",");
    for (text, pair) in [
        ("nope", 1),
        ("a=1.1.1.1,b", 2),
        ("a=name.example", 1),
        ("=1.1.1.1", 1),
        ("a=1.1.1.1,,b=1.1.1.1", 2),
        (over.as_str(), 65),
    ] {
        assert_eq!(
            table(text).err(),
            Some(ModelError::BadResolve { pair }),
            "{text}"
        );
    }
    assert_eq!(
        config("https://gateway.example/v1", "junk").err(),
        Some(ModelError::BadResolve { pair: 1 }),
        "the route's configuration refuses a damaged table"
    );
    Ok(())
}
