//! A module of `serve_journey`: what the shipped `larry serve` says it did
//! (larry#727, larry#504): one typed event on standard output and one count for each
//! refused bearer, each answer the app edge writes (by route template and status, with
//! the time it took) and each reload, read back on the tenant's own metrics route and
//! in the host's totals line. The edge tells the host of each answer through
//! `App::observe`.
//!
//! Source: the OWASP Logging Cheat Sheet (log every authentication failure, never the
//! credential), CWE-778 (insufficient logging), CWE-532 (secrets in logs), CWE-770
//! (attacker named keys must not grow memory), RFC 6750 section 3, and the traffic and
//! error signals of Site Reliability Engineering chapter 6. Requirement proved: an
//! operator reads one line for each refused or answered request and a tenant reads its
//! own counts, no line holds a key, and a log reader that stops reading costs lines,
//! which are counted, and never a request or a clean stop.

pub(super) use crate::ps;
#[path = "submit_lines.rs"]
mod submit_lines;

use std::collections::BTreeMap;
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
use super::{BODY_CEILING, KEY_CAP, TestResult, percentile_line, start_on};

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
    (0..count)
        .map(|_| -> Result<Value, Box<dyn Error>> {
            Ok(json::from_str(&serving.next_raw_line()?)?)
        })
        .collect()
}

/// `tenant`'s whole metrics, read with its own key, after checking the answer is `200`.
fn metrics_body(addr: SocketAddr, tenant: &str, key: &str) -> Result<Value, Box<dyn Error>> {
    let (status, body) = get(addr, &format!("/t/{tenant}/metrics"), Some(key))?;
    if status != 200 {
        return Err(format!("{tenant}'s metrics answered {status}: {body}").into());
    }
    Ok(json::from_str(&body)?)
}

/// `tenant`'s metrics without the members the edge's observer counts: it hears an
/// answer after the caller has it, so they are compared only once its line is out.
fn metrics(addr: SocketAddr, tenant: &str, key: &str) -> Result<Value, Box<dyn Error>> {
    unobserved(metrics_body(addr, tenant, key)?)
}

/// `body` without the members the edge's observer counts, each of which it must hold.
fn unobserved(mut body: Value) -> Result<Value, Box<dyn Error>> {
    let members = body.as_object_mut().ok_or("a metrics object")?;
    for member in ["requests_total", "request_seconds", "answers_missed_total"] {
        members
            .remove(member)
            .ok_or_else(|| format!("the metrics lack {member}"))?;
    }
    Ok(body)
}

/// The metrics body a tenant is owed, with unasked routes (`/tasks`, `/receipts`,
/// `/receipts/read`, `/workspace`) reading zero and no line dropped.
fn counts(tenant: &str, refusals: [u64; 2], answers: [u64; 3], reloads: [u64; 2]) -> Value {
    let [ok, failed] = reloads;
    let [missing, wrong] = refusals;
    let [health, whoami, read] = answers;
    json!({
        "tenant": tenant,
        "auth_refused_total": { "missing_bearer": missing, "wrong_key": wrong },
        "served_total": {
            "/healthz": health, "/whoami": whoami, "/metrics": read,
            "/tasks": 0, "/tasks/cancel": 0, "/receipts": 0, "/receipts/read": 0,
            "/workspace": 0,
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
    let (said, heard) = read_streams(&mut serving, expected.len().saturating_add(3))?;
    assert_eq!(said, expected, "one line for each refusal and route answer");
    let routed: Vec<&Value> = heard
        .iter()
        .map(|line| line.get("status").ok_or("a status"))
        .collect::<Result<_, _>>()?;
    assert_eq!(
        routed,
        [&json!(200), &json!(404), &json!(405)],
        "the probe, the unknown path and the wrong verb are one line each"
    );
    let printed = format!("{said:?}{heard:?}");
    assert!(
        !printed.contains(&acme) && !printed.contains(&beta) && !printed.contains("lk_"),
        "no line holds a key: {printed}"
    );
    serving.read_again(&state)?;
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

/// The line the edge's observer owes an answer no other line names, without its time.
fn answered(method: &str, route: &str, status: u16, tenant: Option<&str>, body: &str) -> Value {
    json!({
        "event": "answered",
        "method": method,
        "route": route,
        "status": status,
        "tenant": tenant,
        "bytes": body.len(),
    })
}

/// The next `count` lines, split into those the authenticator and the routes print and
/// those the observer prints, each stream in its own order: two threads queue them, so
/// only the order within a stream is fixed. An observer line loses its elapsed time,
/// which must be a count of microseconds.
fn read_streams(
    serving: &mut Serving,
    count: usize,
) -> Result<(Vec<Value>, Vec<Value>), Box<dyn Error>> {
    let (mut said, mut heard) = (Vec::new(), Vec::new());
    for mut line in read_events(serving, count)? {
        if line.get("event") != Some(&json!("answered")) {
            said.push(line);
            continue;
        }
        let elapsed = line
            .as_object_mut()
            .and_then(|members| members.remove("elapsed_us"));
        assert!(
            elapsed.as_ref().and_then(Value::as_u64).is_some(),
            "an answered line times its answer: {line}"
        );
        heard.push(line);
    }
    Ok((said, heard))
}

/// The next `request_totals` line, reading past the lines before it, at most `within`.
fn read_totals(serving: &mut Serving, within: usize) -> Result<Value, Box<dyn Error>> {
    for _ in 0..within {
        let line: Value = json::from_str(&serving.next_raw_line()?)?;
        if line.get("event") == Some(&json!("request_totals")) {
            return Ok(line);
        }
    }
    Err(format!("no request_totals line within {within} lines").into())
}

/// Checks the `request_seconds` of a metrics body or totals line: it counts `requests`,
/// its buckets only grow up to that count, and its percentiles are in order.
fn check_histogram(body: &Value, requests: u64) -> TestResult {
    let seconds = body.get("request_seconds").ok_or("a histogram")?;
    assert_eq!(
        seconds.get("count").and_then(Value::as_u64),
        Some(requests),
        "the histogram counts every request: {body}"
    );
    let buckets = seconds
        .get("buckets")
        .and_then(Value::as_array)
        .ok_or("cumulative buckets")?;
    let mut below = 0;
    for bucket in buckets {
        let count = bucket
            .get("count")
            .and_then(Value::as_u64)
            .ok_or("a bucket count")?;
        assert!(count >= below, "the buckets are cumulative: {body}");
        below = count;
    }
    assert_eq!(
        below, requests,
        "the last bucket holds every request: {body}"
    );
    assert_eq!(
        buckets.last().and_then(|last| last.get("le")),
        Some(&json!("+Inf")),
        "the last bucket has no bound: {body}"
    );
    let mut previous = 0.0;
    for rank in ["p50", "p95", "p99"] {
        let bound = seconds
            .get(rank)
            .and_then(Value::as_f64)
            .ok_or("a percentile below the last bound")?;
        assert!(bound >= previous && bound > 0.0, "{rank}: {body}");
        previous = bound;
    }
    Ok(())
}

#[test]
fn a_not_found_an_oversize_body_and_a_wrong_key_are_each_one_counted_answer() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let beta = issue_key(&state, "beta")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let oversize = vec![b'x'; BODY_CEILING.saturating_add(1)];
    let none: &[u8] = b"";
    let mut bodies = Vec::with_capacity(6);
    for (path, sent, key, status) in [
        ("/t/acme/nowhere", none, Some(&acme), 404),
        ("/t/acme/whoami", oversize.as_slice(), Some(&acme), 413),
        ("/t/acme/whoami", none, Some(&beta), 401),
        ("/t/acme/whoami", none, Some(&acme), 200),
        ("/healthz", none, None, 200),
        ("/nowhere", none, None, 400),
    ] {
        let (got, body) = exchange(addr, "GET", path, sent, key.map(String::as_str))?;
        assert_eq!(got, status, "{path}: {body}");
        bodies.push(body);
    }
    let [missing, over, _, _, probe, nameless] =
        <[String; 6]>::try_from(bodies).map_err(|got| format!("six answers: {got:?}"))?;
    let (said, heard) = read_streams(&mut serving, 6)?;
    assert_eq!(
        said,
        vec![refused("acme", "wrong_key"), served("acme", "/whoami")],
        "the wrong key is one line and the route's answer is one line"
    );
    assert_eq!(
        heard,
        vec![
            answered("GET", "unmatched", 404, Some("acme"), &missing),
            answered("GET", "/whoami", 413, Some("acme"), &over),
            answered("GET", "/healthz", 200, None, &probe),
            answered("GET", "unmatched", 400, None, &nameless),
        ],
        "each answer the edge wrote itself is one line"
    );
    let own = metrics_body(addr, "acme", &acme)?;
    assert_eq!(
        own.get("requests_total"),
        Some(&json!({
            "unmatched": { "404": 1 },
            "/whoami": { "200": 1, "413": 1 },
        })),
        "acme reads its own answers by route and status: {own}"
    );
    check_histogram(&own, 3)?;
    assert_eq!(own.get("answers_missed_total"), Some(&json!(0)), "{own}");
    assert_eq!(
        own.get("auth_refused_total"),
        Some(&json!({ "missing_bearer": 0, "wrong_key": 1 })),
        "the wrong key is counted once"
    );
    let other = metrics_body(addr, "beta", &beta)?;
    assert_eq!(
        other.get("requests_total"),
        Some(&json!({})),
        "beta reads nothing of acme: {other}"
    );
    serving.read_again(&state)?;
    let reloading = read_totals(&mut serving, 4)?;
    assert!(
        reloading.get("requests_total").is_some(),
        "a reload prints the host's totals: {reloading}"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    let totals = read_totals(&mut serving, 4)?;
    assert_eq!(
        totals.get("requests_total"),
        Some(&json!({
            "unmatched": { "400": 1, "404": 1 },
            "/whoami": { "200": 1, "401": 1, "413": 1 },
            "/healthz": { "200": 1 },
            "/metrics": { "200": 2 },
        })),
        "the stop prints every answer once: {totals}"
    );
    check_histogram(&totals, 8)?;
    let printed = totals.to_string();
    assert!(
        !printed.contains("lk_") && !printed.contains("nowhere"),
        "no key and no raw path: {printed}"
    );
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
    /// The line the authenticator or the route owes the request, if any.
    event: Option<Value>,
    /// The route label the edge's answer is counted under.
    route: &'static str,
    /// The tenant the edge admits the request for.
    admitted: Option<&'static str>,
    /// Whether the observer owes the answer its line.
    unsaid: bool,
}

/// Answers by route label and status, as `requests_total` shows them.
type Routed = BTreeMap<&'static str, BTreeMap<u16, u64>>;

/// Counts one answer of `route` with `status`.
fn route_up(routed: &mut Routed, route: &'static str, status: u16) {
    let count = routed.entry(route).or_default().entry(status).or_default();
    *count = count.saturating_add(1);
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
    let health = format!("/t/{name}/healthz");
    // A refused bearer: the authenticator's line, and no tenant admitted.
    let denied = |path, key, route, event| Case {
        method: "GET",
        path,
        key,
        status: 401,
        event: Some(event),
        route,
        admitted: None,
        unsaid: false,
    };
    // A route's own answer to an admitted tenant: its handler's line.
    let answer = |path, route| Case {
        method: "GET",
        path,
        key: Some(own.clone()),
        status: 200,
        event: Some(served(name, route)),
        route,
        admitted: Some(name),
        unsaid: false,
    };
    // An answer of the edge's own: only the observer names it.
    let edge = |method, path, key, status, route, admitted| Case {
        method,
        path,
        key,
        status,
        event: None,
        route,
        admitted,
        unsaid: true,
    };
    Ok(match rng.index(8)? {
        0 => {
            bump(&mut tally.answers, 0)?;
            answer(health, "/healthz")
        }
        1 => {
            bump(&mut tally.answers, 1)?;
            answer(format!("/t/{name}/whoami"), "/whoami")
        }
        2 => {
            bump(&mut tally.refusals, 1)?;
            let event = refused(name, "wrong_key");
            denied(health, Some(other), "/healthz", event)
        }
        3 => {
            bump(&mut tally.refusals, 0)?;
            let event = refused(name, "missing_bearer");
            denied(health, None, "/healthz", event)
        }
        4 => {
            let stranger = format!("x{}", rng.index(1_000)?);
            let event = refused(&stranger, "no_key_held");
            let path = format!("/t/{stranger}/whoami");
            denied(path, Some(own.clone()), "/whoami", event)
        }
        5 => {
            let path = format!("/t/{name}/nowhere");
            edge("GET", path, Some(own.clone()), 404, "unmatched", Some(name))
        }
        6 => edge(
            "PUT",
            health,
            Some(own.clone()),
            405,
            "unmatched",
            Some(name),
        ),
        _ => edge("GET", String::from("/healthz"), None, 200, "/healthz", None),
    })
}

/// One pass on a fresh host: every drawn request is answered, each stream of lines is
/// the reference's in order, and each tenant's metrics and the stop's totals are the
/// reference's counts. Returns the trace hash of the lines and the counts.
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
    let (mut said, mut heard) = (Vec::with_capacity(CASES), Vec::new());
    let mut host = Routed::new();
    let mut own: BTreeMap<&str, Routed> = BTreeMap::new();
    for index in 0..CASES {
        let drawn = draw(&mut rng, &keys, &mut tallies)?;
        let sent = drawn.key.as_deref();
        let (status, body) = exchange(addr, drawn.method, &drawn.path, b"", sent)?;
        assert_eq!(
            status, drawn.status,
            "seed {seed:#x} case {index}: {} {} answered {body}",
            drawn.method, drawn.path
        );
        route_up(&mut host, drawn.route, status);
        if let Some(name) = drawn.admitted {
            route_up(own.entry(name).or_default(), drawn.route, status);
        }
        if drawn.unsaid {
            let (method, route) = (drawn.method, drawn.route);
            heard.push(answered(method, route, status, drawn.admitted, &body));
        }
        said.extend(drawn.event);
    }
    // The observer hears answers in order, so the line of a last one of the edge's own
    // says every answer before it is counted.
    let (status, body) = get(addr, "/nowhere", None)?;
    route_up(&mut host, "unmatched", status);
    heard.push(answered("GET", "unmatched", status, None, &body));
    let (lines, observed) = read_streams(&mut serving, said.len().saturating_add(heard.len()))?;
    assert_eq!(
        lines, said,
        "seed {seed:#x}: one line for each owed request"
    );
    assert_eq!(
        observed, heard,
        "seed {seed:#x}: one line for each answer only the edge names"
    );
    let mut trace = Hasher::new();
    for line in lines.iter().chain(&observed) {
        trace.write_framed(line.to_string().as_bytes());
    }
    for ((name, key), tally) in NAMES.into_iter().zip(&keys).zip(tallies) {
        let mut answers = tally.answers;
        bump(&mut answers, 2)?;
        let body = metrics_body(addr, name, key)?;
        let routed = own
            .remove(name)
            .ok_or("a tenant the seed drew answers for")?;
        assert_eq!(
            body.get("requests_total"),
            Some(&json!(routed)),
            "seed {seed:#x}: {name} reads its own answers by route and status"
        );
        check_histogram(&body, routed.values().flat_map(BTreeMap::values).sum())?;
        trace.write_framed(json!(routed).to_string().as_bytes());
        route_up(&mut host, "/metrics", 200);
        let read = unobserved(body)?;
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
    let totals = read_totals(&mut serving, 1)?;
    assert_eq!(
        totals.get("requests_total"),
        Some(&json!(host)),
        "seed {seed:#x}: the stop's totals are every answer once"
    );
    assert_eq!(totals.get("answers_missed_total"), Some(&json!(0)));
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
    let resident = ps::resident(&serving.pid().to_string())?.ok_or("no sample of the host")?;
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
    serving.read_again(&state)?;
    let closed = serving.next_line()?;
    assert!(closed.contains("\"reloaded\":false"), "closed: {closed}");
    assert_eq!(get(addr, "/t/acme/whoami", Some(&acme))?.0, 401);
    assert_eq!(
        read_events(&mut serving, 1)?,
        vec![refused("acme", "no_key_held")],
        "a closed reload holds no key for anyone"
    );
    // The change opens the host with no SIGHUP (larry#1085).
    assert!(revoke(&state, "tenant-0")?.status.success(), "the revoke");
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
    serving.read_again(&state)?;
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert_eq!(status.code(), Some(0), "the stop still exits 0: {stderr}");
    assert!(
        stderr.contains("event lines were still unwritten"),
        "the stop names what it left: {stderr}"
    );
    Ok(())
}
