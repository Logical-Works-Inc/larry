//! A module of `serve_journey`: a tenant lists and reads its kept receipts from the shipped
//! `larry serve` over HTTP (larry#836, part of larry#90).
//!
//! Source: RFC 9110 sections 15.3.1 (200), 15.5.1 (400), 15.5.2 (401) and 15.5.5 (404),
//! CWE-639 (a tenant reaching another's record by naming it), CWE-203 (an answer that
//! tells which records exist) and CWE-770 (unbounded work per caller). Requirement proved:
//! two tenants list and read only their own receipts; another tenant's id and an id nobody
//! holds are answered the same way; the bytes read over HTTP verify offline with `larry
//! verify`; and a `kill -9` of the host loses no receipt from either list.

use std::error::Error;
use std::io::{self, Write as _};
use std::net::SocketAddr;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use lgwks_std::json::{self, Value, json};

use super::serve_cli::{exchange, get};
use super::submit::{World, peak_rss_kib, text_of};
use super::{TestResult, coverage, percentile_line};

/// Requests the load journey sends.
const LOAD: usize = 10_000;

/// Connections the load journey holds open at once, spread evenly over its tenants.
const CLIENTS: usize = 16;

/// The one code for a foreign id, an unknown id and an id that is no id.
const NO_RECEIPT: &str = "no_receipt";

/// `tenant`'s list route.
fn receipts_of(tenant: &str) -> String {
    format!("/t/{tenant}/receipts")
}

/// `tenant`'s read route.
fn read_of(tenant: &str) -> String {
    format!("/t/{tenant}/receipts/read")
}

/// `tenant`'s newest page, as its key reads it.
fn list(world: &World, addr: SocketAddr, tenant: &str) -> Result<(u16, String), Box<dyn Error>> {
    get(addr, &receipts_of(tenant), Some(world.key(tenant)?))
}

/// `tenant`'s read of `task_id`.
fn read(
    world: &World,
    addr: SocketAddr,
    tenant: &str,
    task_id: &str,
) -> Result<(u16, String), Box<dyn Error>> {
    exchange(
        addr,
        "POST",
        &read_of(tenant),
        json!({ "task_id": task_id }).to_string().as_bytes(),
        Some(world.key(tenant)?),
    )
}

/// What a list says of one receipt: its id, digest and byte count.
type Entry = (String, String, u64);

/// The receipts of a one-page list.
fn listed(body: &str) -> Result<Vec<Entry>, Box<dyn Error>> {
    let page: Value = json::from_str(body)?;
    assert_eq!(page.get("next"), Some(&Value::Null), "one page: {body}");
    let mut entries = Vec::new();
    for entry in page
        .get("receipts")
        .and_then(Value::as_array)
        .ok_or("a list has receipts")?
    {
        assert!(
            entry.get("kept_at_ms").and_then(Value::as_u64) > Some(0),
            "each receipt says when it was kept: {body}"
        );
        let bytes = entry
            .get("bytes")
            .and_then(Value::as_u64)
            .ok_or("no byte count")?;
        let entry = entry.to_string();
        entries.push((
            text_of(&entry, "task_id")?,
            text_of(&entry, "task_digest")?,
            bytes,
        ));
    }
    Ok(entries)
}

/// What a list says of the report `sealed`.
fn entry_of(sealed: &str) -> Result<Entry, Box<dyn Error>> {
    Ok((
        text_of(sealed, "task_id")?,
        text_of(sealed, "task_digest")?,
        u64::try_from(sealed.len())?,
    ))
}

/// `tenant`'s submit of one run that echoes `word`: the sealed report.
fn sealed(
    world: &World,
    addr: SocketAddr,
    tenant: &str,
    word: &str,
) -> Result<String, Box<dyn Error>> {
    let (status, report) = world.submit(addr, tenant, &world.document(word, &["echo", word]))?;
    assert_eq!(status, 200, "{tenant}'s {word} runs: {report}");
    Ok(report)
}

/// `larry verify` of `report` as `tenant`, over the host's store with no host asked.
fn verify(world: &World, tenant: &str, report: &str) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .arg("verify")
        .env_clear()
        .env("LARRY_STATE_DIR", world.state_dir())
        .env("LARRY_JOURNAL_KEY_FILE", world.journal_key())
        .env("LARRY_TENANT", tenant)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    coverage::forward(&mut command);
    let mut child = command.spawn()?;
    child
        .stdin
        .take()
        .ok_or("larry verify has a standard input")?
        .write_all(report.as_bytes())?;
    Ok(child.wait_with_output()?)
}

/// `acme`'s report `first` is read by `acme` alone: `globex` is told what it is told of an
/// id nobody holds, and `acme`'s key opens no route of `globex`.
fn only_its_tenant_reads(world: &World, addr: SocketAddr, first: &str) -> TestResult {
    let first_id = text_of(first, "task_id")?;
    assert_eq!(
        read(world, addr, "acme", &first_id)?,
        (200, String::from(first)),
        "acme reads its report byte for byte"
    );
    let foreign = read(world, addr, "globex", &first_id)?;
    assert_eq!(
        (foreign.0, text_of(&foreign.1, "error")?),
        (404, String::from(NO_RECEIPT)),
        "another tenant's id reads as absent: {}",
        foreign.1
    );
    for unknown in ["", "00000000-0000-7000-8000-000000000001", "%"] {
        assert_eq!(
            read(world, addr, "globex", unknown)?,
            foreign,
            "{unknown:?}: an id nobody holds gets the very same answer"
        );
    }
    for path in [receipts_of("globex"), read_of("globex")] {
        let trespass = exchange(addr, "POST", &path, b"{}", Some(world.key("acme")?))?;
        assert_eq!(
            trespass.0, 401,
            "{path}: acme's key opens nothing of globex"
        );
    }
    Ok(())
}

/// `report`, as read over HTTP, passes `larry verify` under its tenant and no other.
fn verifies_offline(world: &World, report: &str) -> TestResult {
    let own = verify(world, "acme", report)?;
    let verdict = String::from_utf8_lossy(&own.stdout);
    assert!(
        own.status.success(),
        "the bytes read over HTTP verify offline: {verdict} {}",
        String::from_utf8_lossy(&own.stderr)
    );
    assert_eq!(
        json::from_str::<Value>(&verdict)?.get("accepted"),
        Some(&Value::from(true)),
        "and say the run was accepted: {verdict}"
    );
    let other = verify(world, "globex", report)?;
    assert!(
        !other.status.success(),
        "another tenant's key refuses them: {}",
        String::from_utf8_lossy(&other.stdout)
    );
    Ok(())
}

#[test]
fn two_tenants_list_and_read_only_their_own_receipts_across_a_kill() -> TestResult {
    let world = World::new(&["acme", "globex"])?;
    let mut serving = world.serve()?;
    let addr = serving.addr();
    let empty = list(&world, addr, "acme")?;
    assert_eq!(
        (empty.0, listed(&empty.1)?),
        (200, Vec::new()),
        "a tenant that ran nothing keeps nothing: {}",
        empty.1
    );
    let first = sealed(&world, addr, "acme", "first")?;
    let second = sealed(&world, addr, "acme", "second")?;
    let theirs = sealed(&world, addr, "globex", "theirs")?;

    let acme_list = list(&world, addr, "acme")?;
    assert_eq!(acme_list.0, 200, "{}", acme_list.1);
    assert_eq!(
        listed(&acme_list.1)?,
        vec![entry_of(&second)?, entry_of(&first)?],
        "acme lists its two runs, the newest first"
    );
    let globex_list = list(&world, addr, "globex")?;
    assert_eq!(
        listed(&globex_list.1)?,
        vec![entry_of(&theirs)?],
        "globex lists only its own"
    );
    let posted = exchange(
        addr,
        "POST",
        &receipts_of("acme"),
        b"{}",
        Some(world.key("acme")?),
    )?;
    assert_eq!(
        posted, acme_list,
        "a list with no cursor is the newest page"
    );
    let queried = get(
        addr,
        "/t/acme/receipts?after=soon.id",
        Some(world.key("acme")?),
    )?;
    assert_eq!(
        queried, acme_list,
        "a query string picks no page: only the body does"
    );

    only_its_tenant_reads(&world, addr, &first)?;

    serving.signal_and_wait("KILL")?;
    let mut serving = world.serve()?;
    let addr = serving.addr();
    assert_eq!(
        list(&world, addr, "acme")?,
        acme_list,
        "acme's list after the kill is the list before it"
    );
    assert_eq!(
        list(&world, addr, "globex")?,
        globex_list,
        "and so is globex's"
    );
    let read_back = read(&world, addr, "acme", &text_of(&second, "task_id")?)?;
    assert_eq!(read_back, (200, second), "the report survives the kill");
    let (_, metrics) = get(addr, "/t/acme/metrics", Some(world.key("acme")?))?;
    let counted: Value = json::from_str(&metrics)?;
    let served = |path: &str| counted.get("served_total").and_then(|all| all.get(path));
    assert_eq!(
        (served("/receipts"), served("/receipts/read")),
        (Some(&Value::from(1)), Some(&Value::from(1))),
        "acme counts its list and its read since the restart: {metrics}"
    );
    let (stopped, stderr) = serving.signal_and_wait("TERM")?;
    assert!(stopped.success(), "the host stops clean: {stderr}");
    verifies_offline(&world, &read_back.1)
}

#[test]
fn a_receipt_request_the_door_cannot_read_is_refused_typed() -> TestResult {
    let world = World::new(&["acme"])?;
    let serving = world.serve()?;
    let addr = serving.addr();
    let cases: [(String, &str); 9] = [
        // A client that forgot to wrap its cursor, and one that sent a list.
        (receipts_of("acme"), r#""7.id""#),
        (receipts_of("acme"), r#"["7.id"]"#),
        (receipts_of("acme"), r#"{"after": 7}"#),
        (receipts_of("acme"), r#"{"after": ""}"#),
        (receipts_of("acme"), r#"{"after": "no-dot"}"#),
        (receipts_of("acme"), r#"{"after": "soon.id"}"#),
        (read_of("acme"), "{}"),
        (read_of("acme"), r#"{"task_id": 7}"#),
        (read_of("acme"), "null"),
    ];
    for (path, body) in cases {
        let (status, answer) = exchange(
            addr,
            "POST",
            &path,
            body.as_bytes(),
            Some(world.key("acme")?),
        )?;
        assert_eq!(
            (status, text_of(&answer, "error")?),
            (400, String::from("bad_request")),
            "{path} {body}: {answer}"
        );
    }
    let (status, answer) = get(addr, &receipts_of("acme"), None)?;
    assert_eq!(status, 401, "no key, no list: {answer}");
    Ok(())
}

#[test]
fn a_receipt_ask_is_one_line_with_the_status_its_client_got() -> TestResult {
    let world = World::new(&["acme"])?;
    let mut serving = world.serve()?;
    let addr = serving.addr();
    let key = world.key("acme")?;
    let (list_path, read_path) = (receipts_of("acme"), read_of("acme"));
    let asks = [
        ("GET", &list_path, "", "/receipts", 200),
        (
            "POST",
            &read_path,
            r#"{"task_id":"x"}"#,
            "/receipts/read",
            404,
        ),
        ("POST", &read_path, "{}", "/receipts/read", 400),
    ];
    let mut owed = Vec::with_capacity(asks.len());
    for (method, path, body, route, status) in asks {
        let (got, answer) = exchange(addr, method, path, body.as_bytes(), Some(key))?;
        assert_eq!(got, status, "{method} {path}: {answer}");
        owed.push(json!({
            "event": "answered", "method": method, "route": route,
            "status": status, "tenant": "acme", "bytes": answer.len(),
        }));
    }
    for wanted in owed {
        let mut said: Value = json::from_str(&serving.next_raw_line()?)?;
        let took = said
            .as_object_mut()
            .and_then(|all| all.remove("elapsed_us"));
        assert_eq!(said, wanted, "one line, with the status the client got");
        assert!(took.is_some(), "the line says what the answer took: {said}");
    }
    let (_, metrics) = get(addr, "/t/acme/metrics", Some(key))?;
    let counted: Value = json::from_str(&metrics)?;
    assert_eq!(
        counted.get("requests_total"),
        Some(&json!({ "/receipts": { "200": 1 }, "/receipts/read": { "400": 1, "404": 1 } })),
        "each ask is counted under its route with its status: {metrics}"
    );
    Ok(())
}

/// What one load client saw: each exchange's latency, and how many answers were wrong.
type Seen = (Vec<Duration>, usize);

/// One tenant's answers before the load starts.
struct Held {
    /// The tenant.
    tenant: &'static str,
    /// Its newest page.
    page: (u16, String),
    /// Its report's id.
    task_id: String,
    /// The read of that id.
    report: (u16, String),
}

/// A load client: `rounds` requests as the tenant of `held`, in turn its list, its report
/// and the report of `foreign`. Any answer that is not the one owed is wrong.
fn load_client(
    world: &World,
    addr: SocketAddr,
    (held, foreign): (&Held, &Held),
    rounds: usize,
) -> Result<Seen, Box<dyn Error>> {
    let mut latencies = Vec::with_capacity(rounds);
    let mut errors = 0_usize;
    for round in 0..rounds {
        let sent = Instant::now();
        let right = match round % 3 {
            0 => list(world, addr, held.tenant)? == held.page,
            1 => read(world, addr, held.tenant, &held.task_id)? == held.report,
            _ => read(world, addr, held.tenant, &foreign.task_id)?.0 == 404,
        };
        latencies.push(sent.elapsed());
        errors = errors.saturating_add(usize::from(!right));
    }
    Ok((latencies, errors))
}

#[test]
fn ten_thousand_receipt_requests_are_served_with_no_error() -> TestResult {
    let tenants = ["acme", "globex", "initech", "umbrella"];
    let world = World::new(&tenants)?;
    let serving = world.serve()?;
    let addr = serving.addr();
    let mut held = Vec::with_capacity(tenants.len());
    for tenant in tenants {
        let report = sealed(&world, addr, tenant, "load")?;
        held.push(Held {
            tenant,
            task_id: text_of(&report, "task_id")?,
            page: list(&world, addr, tenant)?,
            report: (200, report),
        });
    }
    let rounds = LOAD.div_ceil(CLIENTS);
    let started = Instant::now();
    let measured = std::thread::scope(|scope| {
        // Every client is running before the first is joined.
        let mut clients = Vec::with_capacity(CLIENTS);
        let pairs = held.iter().zip(held.iter().cycle().skip(1));
        for pair in pairs.cycle().take(CLIENTS) {
            let world = &world;
            clients.push(scope.spawn(move || {
                load_client(world, addr, pair, rounds).map_err(|cause| cause.to_string())
            }));
        }
        clients
            .into_iter()
            .map(|client| client.join().map_err(|panic| format!("{panic:?}"))?)
            .collect::<Result<Vec<Seen>, String>>()
    })?;
    let wall = started.elapsed();
    let errors: usize = measured.iter().map(|client| client.1).sum();
    let latencies: Vec<Duration> = measured.into_iter().flat_map(|client| client.0).collect();
    assert!(latencies.len() >= LOAD, "{} requests sent", latencies.len());
    let line = format!(
        "{}larry serve receipts: errors {errors}, wall {wall:?}, peak rss {} KiB\n",
        percentile_line("larry serve receipts", latencies),
        peak_rss_kib(serving.pid())?
    );
    io::stderr().lock().write_all(line.as_bytes())?;
    assert_eq!(errors, 0, "every request is answered with its own record");
    Ok(())
}
