//! Seeded simulations of the retry pacing (larry#509, ADR 0158, SD-4).
//!
//! Source: RFC 9110 10.2.3 (`Retry-After`) and 5.6.7 (the three `HTTP-date` forms, whose
//! example instant the date cases use), and full jitter over `lgwks_std::retry::RetryPolicy`.
//! Requirement proved: clients refused at once come back apart, never past the policy's cap
//! or before the gateway's hint; one run replays one wait sequence; a date is read on the
//! client's injected clock.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::retry::RetryPolicy;
use lgwks_std::seeded::Seeded;

use super::{Jitter, full_year, retry_after, seed};
use crate::model::{
    Draft, Kind, Limiter, Message, ModelClient, ModelConfig, ModelError, Role, Route,
};

/// What every test here returns.
type TestResult = Result<(), SimError>;

/// The RFC's example instant, `Sun, 06 Nov 1994 08:49:37 GMT`, in seconds since the epoch.
const EXAMPLE: u64 = 784_111_777;

/// The runs one 429 is told to.
const RUNS: usize = 1_000;

/// Why one simulation could not be driven to its assertions.
#[derive(Debug, lgwks_macros::Error)]
enum SimError {
    /// The stub gateway failed.
    #[error("the stub gateway failed: {0}")]
    Gateway(#[from] io::Error),
    /// The drawn config was refused, or a wait was.
    #[error("the model client refused: {0}")]
    Client(#[from] ModelError),
    /// The stub gateway's thread ended without its result.
    #[error("the stub gateway's thread ended early")]
    Thread,
}

/// One reply of the stub: a status and its `Retry-After`, when it sends one.
type Reply = (u16, Option<&'static str>);

/// Serve one request per reply of `replies`, in order, while `drive` runs against the base URL.
fn gateway<Out>(
    replies: &[Reply],
    drive: impl FnOnce(&str) -> Result<Out, SimError>,
) -> Result<Out, SimError> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            for &(status, hint) in replies {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                stream.set_write_timeout(Some(Duration::from_secs(5)))?;
                drain_request(&mut stream)?;
                answer(&mut stream, status, hint)?;
            }
            Ok::<_, io::Error>(())
        });
        let out = drive(&base)?;
        match server.join() {
            Ok(served) => {
                served?;
                Ok(out)
            }
            Err(_) => Err(SimError::Thread),
        }
    })
}

/// One reply with a completion body on 200 and an error body otherwise.
fn answer(stream: &mut TcpStream, status: u16, hint: Option<&str>) -> io::Result<()> {
    let body = if status == 200 {
        r#"{"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}"#
    } else {
        r#"{"error":{"message":"busy"}}"#
    };
    let hint = match hint {
        Some(value) => format!("retry-after: {value}\r\n"),
        None => String::new(),
    };
    write!(
        stream,
        "HTTP/1.1 {status} Reply\r\n{hint}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// Read one length-delimited request (head plus its declared body) and drop it: the stub
/// answers from its script, never from the bytes.
fn drain_request(stream: &mut TcpStream) -> io::Result<()> {
    let invalid = |why: &'static str| io::Error::new(io::ErrorKind::InvalidData, why);
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 65_536 {
            return Err(invalid("the request head is past 64 KiB"));
        }
        stream.read_exact(&mut byte)?;
        head.extend_from_slice(&byte);
    }
    let count = String::from_utf8_lossy(&head)
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|header| header.0.eq_ignore_ascii_case("content-length"))
        .map(|header| header.1.trim().to_owned())
        .ok_or_else(|| invalid("no content-length"))?
        .parse::<usize>()
        .map_err(|cause| io::Error::new(io::ErrorKind::InvalidData, cause))?;
    let mut body = vec![0_u8; count.min(65_536)];
    stream.read_exact(&mut body)
}

/// The config of a route at `base`: three attempts, the given backoff, a 60 s budget.
fn config(base: &str, backoff_ms: u64) -> Result<ModelConfig, ModelError> {
    let route = Route::new(&Draft {
        id: "keyed",
        kind: Kind::OpenAiChat,
        base_url: base,
        model: "keyed-model",
        key_env: "LARRY_KEY_KEYED",
        temperature: None,
        request_bytes: None,
        residency: None,
        prompt: None,
        describe: "a keyed route the pacing simulations drive",
    })
    .map_err(ModelError::BadRoute)?;
    ModelConfig::for_route(&route, &|name: &str| match name {
        "LARRY_KEY_KEYED" => Some(String::from("keyed-key")),
        "LARRY_MODEL_BACKOFF_MS" => Some(backoff_ms.to_string()),
        "LARRY_MODEL_ATTEMPTS" => Some(String::from("3")),
        "LARRY_MODEL_DEADLINE_MS" => Some(String::from("60000")),
        _ => None,
    })
}

/// One run's client for `tenant` on a virtual clock at `now`: each wait it asks for goes to
/// `waits`, and it retries only when `go_on` and the wait was kept.
fn client(
    config: ModelConfig,
    now: Duration,
    (tenant, run): (&str, &str),
    waits: SyncSender<Duration>,
    go_on: bool,
) -> ModelClient {
    ModelClient::with_limiter(
        config,
        Clock::virtual_at(now),
        Limiter::new(),
        tenant,
        "route",
        move |wait| waits.try_send(wait).is_ok() && go_on,
    )
    .seeded(run)
}

/// A bounded record of the waits a client asks for.
fn record(most: usize) -> (SyncSender<Duration>, Receiver<Duration>) {
    mpsc::sync_channel(most)
}

/// One turn.
fn turn() -> [Message; 1] {
    [Message::new(Role::User, "paced")]
}

/// The first wait of each of the runs that are all told `Retry-After: 2`.
fn thousand_waits() -> Result<Vec<Duration>, SimError> {
    let replies = vec![(429_u16, Some("2")); RUNS];
    gateway(&replies, |base| {
        let config = config(base, 1_000)?;
        let (sender, waits) = record(RUNS);
        for index in 0..RUNS {
            let run = format!("run-{index}");
            let who = ("tenant", run.as_str());
            let outcome = client(config.clone(), Duration::ZERO, who, sender.clone(), false)
                .complete(&turn());
            assert_eq!(
                outcome,
                Err(ModelError::RateLimited {
                    retry_after: Some(2)
                }),
                "{run}: the declined wait returns the refusal"
            );
        }
        Ok(waits.try_iter().collect())
    })
}

/// One 429 told to 1,000 runs: none comes back before the hint or later than the hint plus
/// its backoff, the waits spread evenly over that window, and the same runs replay the same
/// waits.
#[test]
fn sim_one_thousand_clients_after_one_rate_limit_spread_their_retries() -> TestResult {
    let first = thousand_waits()?;
    assert_eq!(first.len(), RUNS, "every run asked to wait once");
    let floor = Duration::from_secs(2);
    let mut tenths = [0_u32; 10];
    for wait in &first {
        let past = wait.checked_sub(floor);
        assert!(
            past.is_some_and(|past| past <= Duration::from_secs(1)),
            "{wait:?} is outside the hint and its one second of backoff"
        );
        let tenth = past
            .and_then(|past| past.as_millis().checked_div(100))
            .and_then(|index| usize::try_from(index.min(9)).ok());
        if let Some(count) = tenth.and_then(|index| tenths.get_mut(index)) {
            *count = count.saturating_add(1);
        }
    }
    assert!(
        tenths.iter().all(|&count| (60..=140).contains(&count)),
        "each tenth of the window holds about a hundred retries: {tenths:?}"
    );
    let mut distinct = first.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert!(distinct.len() > 990, "{} distinct waits", distinct.len());
    assert_eq!(
        thousand_waits()?,
        first,
        "one set of runs, one set of waits"
    );
    Ok(())
}

/// For every run and retry index a seeded wait is the policy at the stream's next word:
/// inside zero to the capped backoff, or that much past a hint, never under it. An unseeded
/// one is the capped backoff, raised to a hint.
#[test]
fn sim_a_seeded_wait_stays_between_the_hint_and_the_cap() -> TestResult {
    let policy = RetryPolicy::new(16, Duration::from_millis(50), Duration::from_secs(600));
    let floor = Duration::from_secs(7);
    assert_eq!(
        policy.delay(u32::MAX, 0),
        Duration::from_secs(30),
        "the cap the sweep reaches is the policy's"
    );
    for case in 0..256_u32 {
        let run = format!("run-{case}");
        let jitter = Jitter::seeded("tenant", "route", &run);
        let mut oracle = Seeded::from_seed(seed("tenant", "route", &run));
        for index in (0..16_u32).chain([u32::MAX]) {
            let cap = policy.delay(index, 0);
            let plain = jitter.wait(policy, index, None)?;
            assert_eq!(
                plain,
                policy.delay(index, oracle.next_u64()),
                "{run} retry {index}: full jitter at the stream's word"
            );
            assert!(plain <= cap, "{run} retry {index}: {plain:?} past {cap:?}");
            let hinted = jitter.wait(policy, index, Some(floor))?;
            assert_eq!(
                hinted,
                floor.saturating_add(policy.delay(index, oracle.next_u64())),
                "{run} retry {index}: the spread sits on top of the hint"
            );
        }
    }
    let unseeded = Jitter::none();
    for index in 0..16_u32 {
        let cap = policy.delay(index, 0);
        assert_eq!(unseeded.wait(policy, index, None)?, cap, "retry {index}");
        assert_eq!(
            unseeded.wait(policy, index, Some(floor))?,
            cap.max(floor),
            "retry {index}: the hint only raises the plain backoff"
        );
    }
    Ok(())
}

/// The waits of one run driven through two 503s and a reply.
fn run_waits(tenant: &str, run: &str) -> Result<Vec<Duration>, SimError> {
    gateway(&[(503, None), (503, None), (200, None)], |base| {
        let (sender, waits) = record(8);
        client(
            config(base, 50)?,
            Duration::ZERO,
            (tenant, run),
            sender,
            true,
        )
        .complete(&turn())?;
        Ok(waits.try_iter().collect())
    })
}

/// One run of one tenant replays one wait sequence through the client; another run of the
/// same tenant and route, and another tenant's, wait differently.
#[test]
fn sim_one_run_replays_one_wait_sequence_and_another_run_differs() -> TestResult {
    let policy = RetryPolicy::new(3, Duration::from_millis(50), Duration::from_secs(60));
    let first = run_waits("tenant-left", "run-a")?;
    assert_eq!(
        run_waits("tenant-left", "run-a")?,
        first,
        "one run, one sequence"
    );
    let mut oracle = Seeded::from_seed(seed("tenant-left", "route", "run-a"));
    let wanted: Vec<Duration> = (0..2)
        .map(|index| policy.delay(index, oracle.next_u64()))
        .collect();
    assert_eq!(first, wanted, "the waits are the run's stream");
    assert_ne!(run_waits("tenant-left", "run-b")?, first, "another run");
    assert_ne!(run_waits("tenant-right", "run-a")?, first, "another tenant");
    assert_ne!(
        seed("ab", "c", "d"),
        seed("a", "bc", "d"),
        "the parts of a seed never run together"
    );
    Ok(())
}

/// A date is read on the client's injected clock: thirty seconds before the RFC's example
/// instant the client is told to wait thirty, though that date is long past on the wall.
#[test]
fn sim_a_date_is_read_on_the_injected_clock() -> TestResult {
    let hint = Some("Sun, 06 Nov 1994 08:49:37 GMT");
    gateway(&[(429, hint)], |base| {
        let (sender, waits) = record(8);
        let now = Duration::from_secs(EXAMPLE.saturating_sub(30));
        let outcome =
            client(config(base, 0)?, now, ("tenant", "run"), sender, false).complete(&turn());
        assert_eq!(
            outcome,
            Err(ModelError::RateLimited {
                retry_after: Some(30)
            }),
            "the hint is the time left on the injected clock"
        );
        assert_eq!(
            waits.try_iter().collect::<Vec<_>>(),
            [Duration::from_secs(30)],
            "and the client asks to wait exactly that"
        );
        Ok(())
    })
}

/// A hint that just fits the time left is waited, and one second past it is the answer with
/// no wait asked for: the 60 s budget on a clock nobody moves.
#[test]
fn sim_the_client_waits_a_hint_that_just_fits_the_deadline() -> TestResult {
    for (hint, seconds, asked) in [("60", 60_u64, true), ("61", 61, false)] {
        gateway(&[(429, Some(hint))], |base| {
            let (sender, waits) = record(8);
            let outcome = client(
                config(base, 0)?,
                Duration::ZERO,
                ("tenant", "run"),
                sender,
                false,
            )
            .complete(&turn());
            assert_eq!(
                outcome,
                Err(ModelError::RateLimited {
                    retry_after: Some(seconds)
                }),
                "{hint}: the refusal names the hint"
            );
            let wanted: &[Duration] = if asked {
                &[Duration::from_secs(60)]
            } else {
                &[]
            };
            assert_eq!(waits.try_iter().collect::<Vec<_>>(), wanted, "{hint}");
            Ok(())
        })?;
    }
    Ok(())
}

/// The module header names the decision that records this retry rule: main took the number
/// it first had, and a stale number sends a reader to another issue's decision (SD-7).
#[test]
fn the_module_header_cites_the_decision_that_owns_it() {
    let header = include_str!("pacing.rs").lines().next();
    let decision =
        include_str!("../../docs/adr/0158-a-retry-is-spread-and-a-dated-hint-is-kept.md");
    assert!(
        header.is_some_and(|line| line.contains("larry#509, ADR 0158")),
        "the header cites its issue and decision: {header:?}"
    );
    assert!(
        decision.contains("larry#509"),
        "the decision names the issue"
    );
}

/// The grammar of `Retry-After`: every accepted form, the bound, a past date, the part of a
/// second that rounds up, and the values that are neither form.
#[test]
fn every_retry_after_form_is_read_or_refused() {
    let before = Duration::from_secs(EXAMPLE.saturating_sub(120));
    let forms = [
        "Sun, 06 Nov 1994 08:49:37 GMT",
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
    ];
    for form in forms {
        assert_eq!(retry_after(form, before), Some(120), "{form}");
        for past in [EXAMPLE, EXAMPLE.saturating_add(1)] {
            let now = Duration::from_secs(past);
            assert_eq!(retry_after(form, now), Some(0), "{form} at {past}");
        }
        let part = Duration::from_millis(EXAMPLE.saturating_mul(1_000).saturating_sub(1_500));
        assert_eq!(retry_after(form, part), Some(2), "{form}: rounded up");
    }
    let read = [
        ("Sun Nov 06 08:49:37 1994", 120),
        // The longest date, 33 bytes: the length bound admits it.
        ("Wednesday, 06-Nov-94 08:49:37 GMT", 120),
        ("Tue Nov 15 08:49:37 1994", 86_400),
        ("0", 0),
        (" 7 ", 7),
        ("86399", 86_399),
        ("86400", 86_400),
        ("86401", 86_400),
        ("340282366920938463463374607431768211456", 86_400),
        ("Thu, 01 Jan 1960 00:00:00 GMT", 0),
    ];
    for (value, wanted) in read {
        assert_eq!(retry_after(value, before), Some(wanted), "{value}");
    }
    let refused = [
        "",
        "-1",
        "+5",
        "1.5",
        "soon",
        "Sun, 06 Nov 1994 08:49:37 UTC",
        "sun, 06 Nov 1994 08:49:37 GMT",
        "Sun 06 Nov 1994 08:49:37 GMT",
        "Sunday, 06 Nov 1994 08:49:37 GMT",
        "Sun, 6 Nov 1994 08:49:37 GMT",
        "Sun, 06 nov 1994 08:49:37 GMT",
        "Sun, 06 Nov 94 08:49:37 GMT",
        "Sun, 31 Feb 1994 08:49:37 GMT",
        "Sun, 06 Nov 1994 24:00:00 GMT",
        "Sun, 06 Nov 1994 08:49:60 GMT",
        "Sun, 06 Nov 1994 8:49:37 GMT",
        "Sun, 06 Nov 1994 08:49:37.5 GMT",
        "Sunday, 06-Nov-1994 08:49:37 GMT",
        "Sunday, 06-Nov-94-1 08:49:37 GMT",
        "Sun Nov 6 08:49:37 1994",
        "Sun Nov  16 08:49:37 1994",
        "Xyz Nov  6 08:49:37 1994",
        "Wednesday, 06-Nov-94 08:49:37 GMT extra",
    ];
    for value in refused {
        assert_eq!(retry_after(value, before), None, "{value}");
    }
}

/// RFC 9110 5.6.7: a two-digit year more than fifty years ahead names the century before.
#[test]
fn a_two_digit_year_is_placed_within_fifty_years() {
    let in_2026 = Duration::from_secs(1_767_225_600);
    let in_2090 = Duration::from_secs(3_786_912_000);
    let cases = [
        (in_2026, 26, 2026),
        (in_2026, 76, 2076),
        (in_2026, 77, 1977),
        (in_2026, 0, 2000),
        (in_2090, 10, 2110),
        (in_2090, 40, 2140),
        (in_2090, 41, 2041),
        (in_2090, 99, 2099),
    ];
    for (now, two, wanted) in cases {
        assert_eq!(full_year(two, now), Some(wanted), "{two} at {now:?}");
    }
}
