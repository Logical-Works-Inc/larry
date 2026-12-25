//! A module of `serve_journey`: what a stranger at the edge of `larry serve` can and cannot learn or
//! borrow (larry#965, larry#480, larry#504). The authenticator now returns one decision for a
//! request, and the pool routes are counted apart from the inline ones.
//!
//! Source: OWASP Authentication Cheat Sheet (the same answer for an unknown account and a wrong
//! password), CWE-203 (observable discrepancy), CWE-204, CWE-287, CWE-532 (secrets in logs), CWE-117
//! (log forging), RFC 6750 section 3. Requirement proved: every refusal reads the same on the wire
//! whether the tenant is keyed, absent or sent a key at all, and says its own reason only in the
//! operator's log; no near miss of a key, a nil or max UUID name or a lookalike tenant name admits
//! anyone, is counted for a real tenant or forges a log line; and a pool route refused at the
//! edge never reaches its door or its served count.

use std::collections::BTreeMap;
use std::error::Error;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use lgwks_deps::storefront::rusqlite;
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;

use super::serve_cli::{Serving, exchange, fresh_state_dir, get, issue_key, revoke};
use super::{TestResult, start_on};

/// How long one raw exchange may take: a bound on a hung host, never a pace.
const RAW_TIMEOUT: Duration = Duration::from_secs(20);

/// The reason lines a refused bearer is owed, each as the host prints it.
fn refused(tenant: &str, reason: &str) -> Value {
    json!({ "event": "auth_refused", "tenant": tenant, "reason": reason })
}

/// One request written byte for byte and the answer read whole, with the `date` header, the one
/// member that may differ between two answers, left out.
fn raw(addr: SocketAddr, request: &str) -> Result<String, Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(RAW_TIMEOUT))?;
    stream.set_write_timeout(Some(RAW_TIMEOUT))?;
    stream.write_all(request.as_bytes())?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer)?;
    let text = String::from_utf8(answer)?;
    let kept: Vec<&str> = text
        .split("\r\n")
        .filter(|line| !line.to_ascii_lowercase().starts_with("date:"))
        .collect();
    Ok(kept.join("\r\n"))
}

/// The request head of `method path` with `headers`, closing after the answer.
fn request(addr: SocketAddr, method: &str, path: &str, key: Option<&str>) -> String {
    let auth = match key {
        Some(token) => format!("authorization: Bearer {token}\r\n"),
        None => String::new(),
    };
    format!(
        "{method} {path} HTTP/1.1\r\nhost: {addr}\r\n{auth}content-length: 0\r\nconnection: close\r\n\r\n"
    )
}

/// The next `count` lines the host printed, each parsed, so a line that is no JSON fails here.
fn lines(serving: &mut Serving, count: usize) -> Result<Vec<Value>, Box<dyn Error>> {
    (0..count)
        .map(|_| -> Result<Value, Box<dyn Error>> {
            Ok(json::from_str(&serving.next_raw_line()?)?)
        })
        .collect()
}

/// `tenant`'s metrics read with its own key.
fn metrics(addr: SocketAddr, tenant: &str, key: &str) -> Result<Value, Box<dyn Error>> {
    let (status, body) = get(addr, &format!("/t/{tenant}/metrics"), Some(key))?;
    if status != 200 {
        return Err(format!("{tenant}'s metrics answered {status}: {body}").into());
    }
    Ok(json::from_str(&body)?)
}

/// The `served_total` a tenant that asked for its metrics once and nothing else is owed.
fn only_metrics() -> Value {
    json!({
        "/healthz": 0, "/whoami": 0, "/metrics": 1, "/tasks": 0, "/tasks/cancel": 0,
        "/receipts": 0, "/receipts/read": 0, "/workspace": 0,
    })
}

/// A request that finds out whether the tenant is keyed gets the same answer, byte for byte, as
/// one that does not; only the operator's log tells the reasons apart, and the lines hold no key.
#[test]
fn sim_a_refusal_reads_the_same_on_the_wire_for_every_secret_state() -> TestResult {
    // Story: an attacker counts bytes and headers of 401s to learn which tenant names hold a key.
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let wrong = format!("{acme}0");
    let states: [(&str, Option<&str>, &str); 4] = [
        ("acme", None, "missing_bearer"),
        ("acme", Some(wrong.as_str()), "wrong_key"),
        ("ghost", Some(acme.as_str()), "no_key_held"),
        ("ghost", None, "no_key_held"),
    ];
    let routes = [
        ("GET", "/healthz"),
        ("POST", "/tasks"),
        ("POST", "/tasks/cancel"),
        ("GET", "/receipts"),
        ("POST", "/receipts/read"),
        ("GET", "/workspace"),
    ];
    let mut owed = Vec::new();
    for (method, route) in routes {
        let mut answers = Vec::new();
        for (tenant, key, reason) in states {
            let path = format!("/t/{tenant}{route}");
            answers.push(raw(addr, &request(addr, method, &path, key))?);
            owed.push(refused(tenant, reason));
        }
        let first = answers.first().ok_or("an answer")?;
        assert!(
            first.starts_with("HTTP/1.1 401"),
            "{method} {route}: a refusal is a 401: {first}"
        );
        for (answer, (tenant, key, _)) in answers.iter().zip(states) {
            assert_eq!(
                answer, first,
                "{method} {route}: {tenant} with {key:?} reads differently from the rest"
            );
        }
    }
    assert_eq!(
        lines(&mut serving, owed.len())?,
        owed,
        "one line for each refusal, each with its own reason and no more"
    );
    let own = metrics(addr, "acme", &acme)?;
    assert_eq!(
        own.get("auth_refused_total"),
        Some(&json!({ "missing_bearer": routes.len(), "wrong_key": routes.len() })),
        "acme counts only its own refusals, not the ghost's: {own}"
    );
    assert_eq!(
        own.get("served_total"),
        Some(&only_metrics()),
        "a route refused at the edge reached no handler and no door: {own}"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    assert!(stderr.is_empty(), "nothing on stderr: {stderr}");
    Ok(())
}

/// Every route the command pool answers refuses a stranger at the edge: one 401 and one log line
/// each, nothing counted as served, and the host's totals name each route by its own path.
#[test]
fn sim_a_pool_route_refused_at_the_edge_is_never_counted_as_served() -> TestResult {
    // Story: an agent retries every route with a pasted wrong key forty times in a row.
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let routes = [
        ("POST", "/tasks"),
        ("POST", "/tasks/cancel"),
        ("GET", "/receipts"),
        ("POST", "/receipts"),
        ("POST", "/receipts/read"),
        ("GET", "/workspace"),
        ("POST", "/workspace"),
    ];
    let wrong = format!("{acme}f");
    let mut owed = Vec::new();
    let mut by_route: BTreeMap<&str, u64> = BTreeMap::new();
    for retry in 0..8 {
        for (method, route) in routes {
            for (tenant, key, reason) in [
                ("acme", None, "missing_bearer"),
                ("acme", Some(wrong.as_str()), "wrong_key"),
                ("ghost", Some(acme.as_str()), "no_key_held"),
            ] {
                let (status, body) =
                    exchange(addr, method, &format!("/t/{tenant}{route}"), b"{}", key)?;
                assert_eq!(
                    (status, body.as_str()),
                    (401, "name yourself"),
                    "retry {retry}: {method} {route} for {tenant}"
                );
                owed.push(refused(tenant, reason));
                let seen = by_route.entry(route).or_default();
                *seen = seen.saturating_add(1);
            }
        }
    }
    assert_eq!(
        lines(&mut serving, owed.len())?,
        owed,
        "a refused pool request is one auth line and never a second from the door"
    );
    let own = metrics(addr, "acme", &acme)?;
    let served: Vec<String> = own
        .get("served_total")
        .and_then(Value::as_object)
        .ok_or("served_total")?
        .iter()
        .filter(|&(_, count)| count.as_u64() != Some(0))
        .map(|(route, count)| format!("{route}={count}"))
        .collect();
    assert_eq!(
        served,
        ["/metrics=1"],
        "only the metrics read was served: {own}"
    );
    assert_eq!(
        own.get("auth_refused_total"),
        Some(&json!({ "missing_bearer": 8 * routes.len(), "wrong_key": 8 * routes.len() })),
        "{own}"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    let mut totals = None;
    for _ in 0..4 {
        let line: Value = json::from_str(&serving.next_raw_line()?)?;
        if line.get("event") == Some(&json!("request_totals")) {
            totals = Some(line);
            break;
        }
    }
    let totals = totals.ok_or("a request_totals line at the stop")?;
    let routed = totals.get("requests_total").ok_or("requests_total")?;
    for (route, count) in by_route {
        assert_eq!(
            routed.get(route).and_then(|statuses| statuses.get("401")),
            Some(&json!(count)),
            "{route}: every refusal is counted once under its own path: {totals}"
        );
        assert_eq!(
            routed.get(route).and_then(|statuses| statuses.get("200")),
            None,
            "{route}: nothing was answered 200: {totals}"
        );
    }
    Ok(())
}

/// Near misses of a key, mutated from a seed, admit no one, are each one `wrong_key` line, and
/// appear in no line: the log holds the reason and never the token that was tried.
#[test]
fn sim_a_near_miss_of_a_key_never_admits_and_never_reaches_the_log() -> TestResult {
    // Story: a password manager fills the key with a stray character, a case change or a cut tail.
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let beta = issue_key(&state, "beta")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let mut tried = Vec::new();
    for seed in [1_u64, 0x0965_0480, 0xFACE_FEED] {
        let mut rng = Seeded::from_seed(seed);
        for _ in 0..40 {
            let key = if rng.index(2)? == 0 { &acme } else { &beta };
            let mut chars: Vec<char> = key.chars().collect();
            let at = rng.index(chars.len())?;
            match rng.index(6)? {
                0 => {
                    let slot = chars.get_mut(at).ok_or("a char")?;
                    *slot = if *slot == '0' { '1' } else { '0' };
                }
                1 => {
                    chars.pop();
                }
                2 => chars.push('0'),
                3 => chars.insert(at, '\u{200b}'),
                4 => chars = key.to_uppercase().chars().collect(),
                _ => chars.swap(0, at.max(1)),
            }
            let near: String = chars.into_iter().collect();
            if near == acme || near == beta || !near.is_ascii() {
                // A header cannot carry a non-ASCII byte, and an unchanged key is no near miss.
                continue;
            }
            tried.push(near);
        }
    }
    assert!(
        tried.len() > 50,
        "the seeds drew near misses: {}",
        tried.len()
    );
    let mut owed = Vec::new();
    for near in &tried {
        let (status, body) = get(addr, "/t/acme/whoami", Some(near))?;
        assert_eq!((status, body.as_str()), (401, "name yourself"), "{near}");
        owed.push(refused("acme", "wrong_key"));
    }
    assert_eq!(
        get(addr, "/t/acme/whoami", Some(&acme))?,
        (200, String::from("{\"principal\":\"acme\"}")),
        "the real key still serves after every near miss"
    );
    let printed = lines(&mut serving, owed.len().saturating_add(1))?;
    let (said, served) = printed.split_at(owed.len());
    assert_eq!(
        said, owed,
        "one wrong_key line for each near miss, in order"
    );
    assert_eq!(
        served,
        [json!({ "event": "served", "tenant": "acme", "route": "/whoami", "status": 200 })]
    );
    let text = format!("{printed:?}");
    for near in &tried {
        assert!(
            !text.contains(near.as_str()),
            "the log repeats a tried token: {near}"
        );
    }
    assert!(
        !text.contains(&acme) && !text.contains(&beta),
        "the log holds a key"
    );
    let own = metrics(addr, "acme", &acme)?;
    assert_eq!(
        own.get("auth_refused_total"),
        Some(&json!({ "missing_bearer": 0, "wrong_key": owed.len() })),
        "{own}"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    Ok(())
}

/// Tenant names that look like `acme` and are not: none borrows acme's key, is counted as acme or
/// writes a line that is not one JSON object of the host's own.
#[test]
fn sim_a_lookalike_tenant_name_borrows_no_key_and_no_count() -> TestResult {
    // Story: homoglyphs, a trailing dot, a zero-width space and an encoded newline walk up to acme.
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let long = "a".repeat(10_000);
    let names = [
        "ACME",
        "Acme",
        "acme.",
        "acme%20",
        "%20acme",
        "acme%00",
        "acme%0a",
        "acme%0d%0a",
        "acme%22%7D",
        "acme%E2%80%8B",
        "%D0%B0cme",
        "acm%C3%A9",
        "acme%2F..",
        "..%2Facme",
        "acme%2Fwhoami",
        "acme;x",
        "acme%3Fx",
        "acme%23",
        "acme-",
        "_acme",
        "ac%6De%00",
        &long,
    ];
    for name in names {
        for route in ["/healthz", "/whoami", "/metrics"] {
            let (status, body) = get(addr, &format!("/t/{name}{route}"), Some(&acme))?;
            assert_ne!(
                status, 200,
                "{name:.40}{route}: a lookalike was served: {body}"
            );
            assert!(
                !body.contains("acme"),
                "{name:.40}{route}: the answer names acme: {body}"
            );
        }
    }
    assert_eq!(get(addr, "/t/acme/healthz", Some(&acme))?.0, 200);
    let own = metrics(addr, "acme", &acme)?;
    assert_eq!(
        own.get("auth_refused_total"),
        Some(&json!({ "missing_bearer": 0, "wrong_key": 0 })),
        "no lookalike was counted as acme: {own}"
    );
    assert_eq!(
        own.get("served_total")
            .and_then(|served| served.get("/healthz")),
        Some(&json!(1)),
        "only the real request was counted: {own}"
    );
    // Every line the host printed is one JSON object of its own kinds: no name forged a line.
    let mut seen = 0_usize;
    loop {
        let line = serving.next_raw_line()?;
        let parsed: Value = json::from_str(&line)?;
        let event = parsed
            .get("event")
            .and_then(Value::as_str)
            .ok_or("an event line")?;
        assert!(
            ["auth_refused", "served", "answered"].contains(&event),
            "an unknown event: {line:.200}"
        );
        if parsed.get("tenant") == Some(&json!("acme")) {
            assert_ne!(
                event, "auth_refused",
                "a lookalike was named acme: {line:.200}"
            );
        }
        seen = seen.saturating_add(1);
        if event == "served" && parsed.get("route") == Some(&json!("/metrics")) {
            break;
        }
    }
    assert!(seen > 0, "the host printed nothing");
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    Ok(())
}

/// A key a build stored under the nil or max UUID admits nobody over HTTP, its own key included,
/// before and after a reload, while a neighbour is served and `serve revoke` still removes the
/// row.
#[test]
fn a_stored_nil_or_max_uuid_tenant_admits_nobody_over_http_and_can_be_revoked() -> TestResult {
    // Story: a restore from last month's backup brings back a key row a newer build refuses.
    let state = fresh_state_dir()?;
    let alpha = issue_key(&state, "alpha")?;
    let reserved = [
        "00000000-0000-0000-0000-000000000000",
        "ffffffff-ffff-ffff-ffff-ffffffffffff",
        "FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF",
    ];
    let mut keys = Vec::new();
    for (number, name) in reserved.iter().enumerate() {
        let stand_in = format!("stand{number}");
        let key = issue_key(&state, &stand_in)?;
        let conn = rusqlite::Connection::open(state.join("executor.db"))?;
        conn.execute(
            "UPDATE tenant_keys SET tenant = ?1 WHERE tenant = ?2",
            rusqlite::params![name, stand_in],
        )?;
        keys.push(key);
    }
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    for round in 0..2 {
        for (name, key) in reserved.iter().zip(&keys) {
            for route in ["healthz", "whoami"] {
                let (status, body) = get(addr, &format!("/t/{name}/{route}"), Some(key))?;
                assert_eq!(
                    (status, body.as_str()),
                    (401, "name yourself"),
                    "round {round}: {name} {route} was admitted with its own key"
                );
            }
        }
        assert_eq!(
            get(addr, "/t/alpha/whoami", Some(&alpha))?,
            (200, String::from("{\"principal\":\"alpha\"}")),
            "round {round}: the neighbour is served"
        );
        serving.read_again(&state)?;
        assert!(
            serving.next_line()?.contains("\"reloaded\":true"),
            "round {round}: the reload"
        );
    }
    for name in reserved {
        let output = revoke(&state, name)?;
        assert!(
            output.status.success(),
            "{name}: serve revoke removes a reserved row: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    Ok(())
}
