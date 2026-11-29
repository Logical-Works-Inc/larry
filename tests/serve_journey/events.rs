//! A module of `serve_journey`: what the shipped `larry serve` says it did
//! (larry#727, part of larry#504): one typed event on standard output and one count
//! for each refused bearer, each request a Larry route answers and each reload, read
//! back on the tenant's own metrics route.
//!
//! Source: the OWASP Logging Cheat Sheet (log every authentication failure, never the
//! credential), CWE-778 (insufficient logging), CWE-532 (secrets in logs), CWE-770
//! (attacker named keys must not grow memory), RFC 6750 section 3, and the traffic and
//! error signals of Site Reliability Engineering chapter 6. Requirement proved: an
//! operator reads one line for each refused or answered request and a tenant reads its
//! own counts, no line holds a key, and a log reader that stops reading costs lines,
//! which are counted, and never a request or a clean stop.

#[path = "../support/ps.rs"]
pub(super) mod ps;

use std::error::Error;
use std::io::{self, Write as _};
use std::net::SocketAddr;
use std::time::Instant;

use lgwks_std::hash::Hasher;
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;

use super::serve_cli::{
    Serving, exchange, fill_key_store, fresh_state_dir, get, issue_key, probe_body, revoke,
};
use super::{KEY_CAP, TestResult, percentile_line, start_on};

/// The seeds the sim sweeps.
const SEEDS: [u64; 4] = [1, 2, 0x5EED_0089, 0xDEAD_BEEF];

/// Requests one seeded pass sends.
const CASES: usize = 192;

/// The tenants the sim holds keys for.
const NAMES: [&str; 3] = ["alpha", "beta", "gamma"];

/// Requests the access line journey sends.
const REQUESTS: usize = 1_000;

/// Requests the stalled reader journey sends: more event lines than the pipe, the
/// test's own backlog and the host's queue of 4,096 lines hold together.
const STALLED_REQUESTS: usize = 7_000;

/// The event line a refused bearer is owed.
fn refused(tenant: &str, reason: &str) -> Value {
    json!({ "event": "auth_refused", "tenant": tenant, "reason": reason })
}

/// The event line an answered route is owed.
fn served(tenant: &str, route: &str) -> Value {
    json!({ "event": "served", "tenant": tenant, "route": route, "status": 200 })
}

/// The next `count` lines the host printed, each parsed.
fn read_events(serving: &mut Serving, count: usize) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut events = Vec::with_capacity(count);
    for _ in 0..count {
        let line = serving.next_raw_line()?;
        events.push(json::from_str(&line)?);
    }
    Ok(events)
}

/// `tenant`'s metrics, read with its own key, after checking the answer is `200`.
fn metrics(addr: SocketAddr, tenant: &str, key: &str) -> Result<Value, Box<dyn Error>> {
    let (status, body) = get(addr, &format!("/t/{tenant}/metrics"), Some(key))?;
    if status != 200 {
        return Err(format!("{tenant}'s metrics answered {status}: {body}").into());
    }
    Ok(json::from_str(&body)?)
}

/// The metrics body a tenant is owed: its refusals as missing and wrong, its answers
/// as health, whoami and metrics, the host's reloads as ok and failed, and no dropped
/// line.
fn counts(tenant: &str, refusals: [u64; 2], answers: [u64; 3], reloads: [u64; 2]) -> Value {
    let [ok, failed] = reloads;
    let [missing, wrong] = refusals;
    let [health, whoami, read] = answers;
    json!({
        "tenant": tenant,
        "auth_refused_total": { "missing_bearer": missing, "wrong_key": wrong },
        "served_total": {
            "/healthz": health, "/whoami": whoami, "/metrics": read,
            "/tasks": 0, "/receipts": 0, "/receipts/read": 0,
        },
        "reload_total": { "ok": ok, "failed": failed },
        "events_dropped_total": 0,
    })
}

#[test]
fn a_wrong_key_is_one_auth_refused_event_and_the_metrics_route_counts_it() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let beta = issue_key(&state, "beta")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    for (method, path, key, status) in [
        ("GET", "/t/acme/whoami", Some(&beta), 401),
        ("GET", "/t/acme/whoami", None, 401),
        ("GET", "/t/ghost/whoami", Some(&acme), 401),
        ("GET", "/t/acme/healthz", Some(&acme), 200),
        ("GET", "/t/acme/whoami", Some(&acme), 200),
        ("GET", "/healthz", None, 200),
        ("GET", "/t/acme/nowhere", Some(&acme), 404),
        ("PUT", "/t/acme/healthz", Some(&acme), 405),
    ] {
        let answered = exchange(addr, method, path, b"", key.map(String::as_str))?;
        assert_eq!(answered.0, status, "{method} {path}: {answered:?}");
    }
    assert_eq!(
        metrics(addr, "acme", &acme)?,
        counts("acme", [1, 1], [1, 1, 1], [0, 0]),
        "acme reads its own counts, and an unkeyed name is counted for no one"
    );
    assert_eq!(
        metrics(addr, "beta", &beta)?,
        counts("beta", [0, 0], [0, 0, 1], [0, 0]),
        "beta sees nothing of acme"
    );
    assert_eq!(
        get(addr, "/t/acme/metrics", Some(&beta))?.0,
        401,
        "the metrics route needs the tenant's own key"
    );
    let expected = [
        refused("acme", "wrong_key"),
        refused("acme", "missing_bearer"),
        refused("ghost", "no_key_held"),
        served("acme", "/healthz"),
        served("acme", "/whoami"),
        served("acme", "/metrics"),
        served("beta", "/metrics"),
        refused("acme", "wrong_key"),
    ];
    let mut printed = String::new();
    for wanted in &expected {
        let line = serving.next_raw_line()?;
        assert_eq!(&json::from_str::<Value>(&line)?, wanted, "the line: {line}");
        printed.push_str(&line);
    }
    assert!(
        !printed.contains(&acme) && !printed.contains(&beta) && !printed.contains("lk_"),
        "no line holds a key: {printed}"
    );
    serving.signal("HUP")?;
    let ack = serving.next_line()?;
    assert!(ack.contains("\"reloaded\":true"), "the reload: {ack}");
    assert_eq!(
        metrics(addr, "acme", &acme)?,
        counts("acme", [1, 2], [1, 1, 2], [1, 0]),
        "the counts survive a reload, which is counted"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    assert!(stderr.is_empty(), "a clean stop prints nothing: {stderr}");
    Ok(())
}

/// One drawn request, the status owed and the event line owed, if any.
struct Case {
    /// The request's verb.
    method: &'static str,
    /// The request target.
    path: String,
    /// The bearer key sent, if any.
    key: Option<String>,
    /// The expected status.
    status: u16,
    /// The one line the request is owed.
    event: Option<Value>,
}

/// What the reference counts for one tenant.
#[derive(Clone, Copy, Default)]
struct Tally {
    /// Refusals as missing bearer and wrong key.
    refusals: [u64; 2],
    /// Answers as health, whoami and metrics.
    answers: [u64; 3],
}

/// Counts one more in `slot`.
fn bump<const N: usize>(slots: &mut [u64; N], slot: usize) -> Result<(), Box<dyn Error>> {
    let count = slots.get_mut(slot).ok_or("a counted slot")?;
    *count = count.saturating_add(1);
    Ok(())
}

/// One request from the seed with what the reference owes it, counted in `tallies`.
fn draw(
    rng: &mut Seeded,
    keys: &[String],
    tallies: &mut [Tally; NAMES.len()],
) -> Result<Case, Box<dyn Error>> {
    let at = rng.index(NAMES.len())?;
    let name = *NAMES.get(at).ok_or("a tenant")?;
    let own = keys.get(at).ok_or("its key")?.clone();
    let other = keys
        .get(
            at.saturating_add(1)
                .checked_rem(NAMES.len())
                .ok_or("a tenant")?,
        )
        .ok_or("another key")?
        .clone();
    let tally = tallies.get_mut(at).ok_or("a tally")?;
    let case = |method, path: String, key, status, event| Case {
        method,
        path,
        key,
        status,
        event,
    };
    let health = format!("/t/{name}/healthz");
    Ok(match rng.index(8)? {
        0 => {
            bump(&mut tally.answers, 0)?;
            case(
                "GET",
                health,
                Some(own),
                200,
                Some(served(name, "/healthz")),
            )
        }
        1 => {
            bump(&mut tally.answers, 1)?;
            let path = format!("/t/{name}/whoami");
            case("GET", path, Some(own), 200, Some(served(name, "/whoami")))
        }
        2 => {
            bump(&mut tally.refusals, 1)?;
            case(
                "GET",
                health,
                Some(other),
                401,
                Some(refused(name, "wrong_key")),
            )
        }
        3 => {
            bump(&mut tally.refusals, 0)?;
            case(
                "GET",
                health,
                None,
                401,
                Some(refused(name, "missing_bearer")),
            )
        }
        4 => {
            let stranger = format!("x{}", rng.index(1_000)?);
            let event = refused(&stranger, "no_key_held");
            let path = format!("/t/{stranger}/whoami");
            case("GET", path, Some(own), 401, Some(event))
        }
        5 => case("GET", format!("/t/{name}/nowhere"), Some(own), 404, None),
        6 => case("PUT", health, Some(own), 405, None),
        _ => case("GET", String::from("/healthz"), None, 200, None),
    })
}

/// One pass on a fresh host: every drawn request is answered, the lines are the
/// reference's lines in order, and each tenant's metrics are the reference's counts.
/// Returns the trace hash of the lines and the counts.
fn run_pass(seed: u64) -> Result<String, Box<dyn Error>> {
    let state = fresh_state_dir()?;
    let mut keys = Vec::with_capacity(NAMES.len());
    for name in NAMES {
        keys.push(issue_key(&state, name)?);
    }
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let mut rng = Seeded::from_seed(seed);
    let mut tallies = [Tally::default(); NAMES.len()];
    let mut owed = Vec::with_capacity(CASES);
    for index in 0..CASES {
        let drawn = draw(&mut rng, &keys, &mut tallies)?;
        let sent = drawn.key.as_deref();
        let (status, body) = exchange(addr, drawn.method, &drawn.path, b"", sent)?;
        assert_eq!(
            status, drawn.status,
            "seed {seed:#x} case {index}: {} {} answered {body}",
            drawn.method, drawn.path
        );
        owed.extend(drawn.event);
    }
    let lines = read_events(&mut serving, owed.len())?;
    assert_eq!(
        lines, owed,
        "seed {seed:#x}: one line for each owed request"
    );
    let mut trace = Hasher::new();
    for line in &lines {
        trace.write_framed(line.to_string().as_bytes());
    }
    for ((name, key), tally) in NAMES.into_iter().zip(&keys).zip(tallies) {
        let mut answers = tally.answers;
        bump(&mut answers, 2)?;
        let read = metrics(addr, name, key)?;
        assert_eq!(
            read,
            counts(name, tally.refusals, answers, [0, 0]),
            "seed {seed:#x}: {name}'s counts are the reference's"
        );
        assert_eq!(
            read_events(&mut serving, 1)?,
            vec![served(name, "/metrics")],
            "seed {seed:#x}: nothing was printed beyond the owed lines"
        );
        trace.write_framed(read.to_string().as_bytes());
    }
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "seed {seed:#x}: stops clean: {stderr}");
    Ok(lgwks_std::hex::encode(trace.finalize().as_bytes()))
}

#[test]
fn sim_every_request_is_one_event_and_one_count_for_every_seed() -> TestResult {
    let mut traces = Vec::with_capacity(SEEDS.len());
    for seed in SEEDS {
        let first = run_pass(seed)?;
        assert_eq!(
            run_pass(seed)?,
            first,
            "seed {seed:#x}: the same seed gives the same trace"
        );
        traces.push(first);
    }
    traces.sort_unstable();
    traces.dedup();
    assert_eq!(traces.len(), SEEDS.len(), "each seed draws its own trace");
    Ok(())
}

#[test]
fn a_thousand_requests_are_each_one_served_line_and_the_metrics_count_them() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let mut latencies = Vec::with_capacity(REQUESTS);
    for round in 0..REQUESTS {
        let started = Instant::now();
        let (status, _) = get(addr, "/t/acme/whoami", Some(&acme))?;
        latencies.push(started.elapsed());
        assert_eq!(status, 200, "request {round}");
    }
    let (_, resident) = ps::sample(&serving.pid().to_string()).ok_or("no sample of the host")?;
    let wanted = served("acme", "/whoami");
    for (index, line) in read_events(&mut serving, REQUESTS)?.iter().enumerate() {
        assert_eq!(line, &wanted, "line {index}");
    }
    let read = metrics(addr, "acme", &acme)?;
    let thousand = u64::try_from(REQUESTS)?;
    assert_eq!(
        read,
        counts("acme", [0, 0], [0, thousand, 1], [0, 0]),
        "every request is counted and no line was dropped"
    );
    let report = percentile_line("larry serve with an event line each", latencies);
    let mut err = io::stderr().lock();
    err.write_all(report.as_bytes())?;
    writeln!(err, "host resident after them: {resident} KiB")?;
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    assert!(stderr.is_empty(), "a clean stop prints nothing: {stderr}");
    Ok(())
}

#[test]
fn a_failed_reload_is_counted_and_costs_no_counts() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    assert_eq!(get(addr, "/t/acme/whoami", Some(&acme))?.0, 200);
    fill_key_store(&state, 0, KEY_CAP)?;
    serving.signal("HUP")?;
    let closed = serving.next_line()?;
    assert!(closed.contains("\"reloaded\":false"), "closed: {closed}");
    assert_eq!(get(addr, "/t/acme/whoami", Some(&acme))?.0, 401);
    assert_eq!(
        read_events(&mut serving, 1)?,
        vec![refused("acme", "no_key_held")],
        "a closed reload holds no key for anyone"
    );
    assert!(revoke(&state, "tenant-0")?.status.success(), "the revoke");
    serving.signal("HUP")?;
    let open = serving.next_line()?;
    assert!(open.contains("\"reloaded\":true"), "open again: {open}");
    assert_eq!(
        metrics(addr, "acme", &acme)?,
        counts("acme", [0, 0], [0, 1, 1], [1, 1]),
        "both reloads are counted and the earlier answer is still counted"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    Ok(())
}

#[test]
fn a_killed_host_keeps_its_printed_lines_and_counts_again_from_zero() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    assert_eq!(get(addr, "/t/acme/whoami", Some(&acme))?.0, 200);
    assert_eq!(get(addr, "/t/acme/whoami", None)?.0, 401);
    assert_eq!(
        read_events(&mut serving, 2)?,
        vec![served("acme", "/whoami"), refused("acme", "missing_bearer")],
        "both lines are out before the kill"
    );
    let (killed, _) = serving.signal_and_wait("KILL")?;
    assert!(!killed.success(), "the host was killed: {killed}");
    let mut again = start_on(&state)?;
    assert_eq!(
        metrics(again.addr(), "acme", &acme)?,
        counts("acme", [0, 0], [0, 0, 1], [0, 0]),
        "the counts start at zero: the printed lines are the record"
    );
    assert_eq!(
        read_events(&mut again, 1)?,
        vec![served("acme", "/metrics")]
    );
    let (status, stderr) = again.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    Ok(())
}

#[test]
fn a_stalled_log_reader_costs_counted_lines_and_never_a_request_or_the_stop() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    for round in 0..STALLED_REQUESTS {
        let answered = get(addr, "/t/acme/healthz", Some(&acme))?;
        assert_eq!(
            answered,
            (200, probe_body()),
            "request {round} answers while no line is read"
        );
    }
    let read = metrics(addr, "acme", &acme)?;
    let dropped = read
        .get("events_dropped_total")
        .and_then(Value::as_u64)
        .ok_or("the metrics count dropped lines")?;
    assert!(
        dropped > 0,
        "the full queue drops lines and counts them: {read}"
    );
    assert_eq!(
        read.get("served_total")
            .and_then(|answers| answers.get("/healthz")),
        Some(&json!(STALLED_REQUESTS)),
        "a dropped line is still a counted request: {read}"
    );
    serving.signal("HUP")?;
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert_eq!(status.code(), Some(0), "the stop still exits 0: {stderr}");
    assert!(
        stderr.contains("event lines were still unwritten"),
        "the stop names what it left: {stderr}"
    );
    Ok(())
}
