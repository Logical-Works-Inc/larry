//! Journeys against the shipped `larry serve` (larry#88, larry#89), as an
//! operator, an orchestrator and a service tenant live them: issue a key, start
//! the host, probe it with and without the key, stop it, kill it, start it again.
//!
//! Source: the Kubernetes liveness and readiness probe contract (an HTTP `GET`
//! answered `200` while serving), the SIGTERM-then-drain shutdown every
//! orchestrator sends before SIGKILL, RFC 6750 section 3 (a missing or wrong
//! bearer token is `401` with `WWW-Authenticate: Bearer`), OWASP's API key
//! guidance (store a digest, show the key once, rotate by reissuing), RFC 9110
//! sections 15.5.1 and 15.5.14 (`400`, `413`), and POSIX exit-status
//! conventions. Requirement proved: the binary, started with a cleared
//! environment from a directory that is not the repository, admits a tenant
//! request only with that tenant's current key, answers liveness with none,
//! refuses an oversize body at the edge, exits 0 on SIGTERM or SIGINT and stops
//! accepting, leaves its port free after a kill -9 with its keys intact, and
//! refuses a malformed or taken address, a missing state directory or a bad
//! tenant name with a message naming it and exit 1.

use crate::host_stop::send_signal;
use crate::serve_cli;

use crate::coverage;
#[cfg(unix)]
pub(crate) use crate::deadline;
use crate::larry_guard;
#[path = "support/pki.rs"]
mod pki;
#[path = "serve_journey/tls.rs"]
mod tls;
#[path = "support/tls_client.rs"]
mod tls_client;
#[path = "serve_journey/tls_material.rs"]
mod tls_material;

#[path = "serve_journey/auth_edge.rs"]
mod auth_edge;
// A task runs under each of the next four, and Larry runs none on Windows.
#[cfg(unix)]
#[path = "serve_journey/cancel.rs"]
mod cancel;
#[path = "serve_journey/edge_answers.rs"]
mod edge_answers;
#[path = "serve_journey/events.rs"]
mod events;
use crate::journal_key;
#[cfg(unix)]
use crate::origin;
#[path = "serve_journey/receipt_asks.rs"]
mod receipt_asks;
#[cfg(unix)]
#[path = "serve_journey/receipts.rs"]
mod receipts;
#[path = "serve_journey/restore.rs"]
mod restore;
#[path = "serve_journey/stop.rs"]
mod stop;
#[cfg(unix)]
#[path = "serve_journey/submit.rs"]
mod submit;
#[cfg(unix)]
#[path = "serve_journey/workspace.rs"]
mod workspace;

use std::error::Error;
use std::io::{self, BufRead, BufReader, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use larry_guard::Larry;
use lgwks_std::json::{self, Value};
use serve_cli::{
    EXIT_ONE, Serving, exchange, fill_key_store, fresh_state_dir, get, issue_key, probe_body,
    read_again, revoke,
};

/// Keyed probes each latency column of the revoke journey samples.
const REVOKE_PROBES: usize = 1_000;

/// The edge's key cap, `MAX_TENANT_KEYS`: a store holds at most this many rows.
const KEY_CAP: usize = 65_536;

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Probes the latency case samples.
const SAMPLES: usize = 256;

/// The edge's body ceiling, 1 MiB; one byte past it is refused.
const BODY_CEILING: usize = 1024 * 1024;

/// The edge's answer to a request with no valid key for its tenant.
const UNKNOWN: &str = "name yourself";

/// The probe path of the one tenant most journeys key.
const ACME_PROBE: &str = "/t/acme/healthz";

/// A host on `addr` over the store in `state`.
fn start_at(addr: &str, state: &Path) -> Result<Serving, Box<dyn Error>> {
    let dir = state.display().to_string();
    Serving::start(&[
        ("LARRY_SERVE_ADDR", addr),
        ("LARRY_STATE_DIR", dir.as_str()),
    ])
}

/// A host on a free loopback port over `state`.
fn start_on(state: &Path) -> Result<Serving, Box<dyn Error>> {
    start_at("127.0.0.1:0", state)
}

/// The message of a start that must be refused; an error if the host was served.
fn refusal(started: Result<Serving, Box<dyn Error>>, what: &str) -> Result<String, Box<dyn Error>> {
    match started {
        Ok(_) => Err(format!("{what} was served").into()),
        Err(error) => Ok(error.to_string()),
    }
}

/// A fresh state directory with a key for `acme`, a host over it, and the key. The
/// directory's guard comes back with them, so the host's store outlives this call (larry#267).
fn start() -> Result<(Serving, String, serve_cli::TempDir), Box<dyn Error>> {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    Ok((start_on(&state)?, key, state))
}

/// The member `name` of the JSON `body`, as text.
fn text_of(body: &str, name: &str) -> Result<String, Box<dyn Error>> {
    let answer: Value = json::from_str(body)?;
    answer
        .get(name)
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| format!("no text member {name}: {body}").into())
}

/// The sample at percentile `per_cent` of `sorted`, nearest rank.
fn percentile(sorted: &[Duration], per_cent: usize) -> Duration {
    let rank = sorted.len().saturating_mul(per_cent).div_ceil(100);
    match sorted.get(rank.saturating_sub(1)) {
        Some(&sample) => sample,
        None => Duration::ZERO,
    }
}

#[test]
fn a_health_probe_answers_on_production_defaults() -> TestResult {
    let (mut serving, key, _state) = start()?;
    assert_eq!(
        get(serving.addr(), "/healthz", None)?,
        (200, String::from("ok")),
        "the edge answers liveness with no tenant and no key"
    );
    let mut latencies = Vec::with_capacity(SAMPLES);
    for round in 0..SAMPLES {
        let started = Instant::now();
        let (status, body) = get(serving.addr(), ACME_PROBE, Some(&key))?;
        latencies.push(started.elapsed());
        assert_eq!(status, 200, "probe {round} answers 200");
        assert_eq!(body, probe_body(), "probe {round} answers the fixed body");
    }
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "SIGTERM exits 0: {status}, {stderr}");
    assert!(stderr.is_empty(), "a clean stop prints nothing: {stderr}");
    latencies.sort_unstable();
    let line = format!(
        "larry serve keyed probe over {SAMPLES} requests: p50 {:?} p95 {:?} p99 {:?}\n",
        percentile(&latencies, 50),
        percentile(&latencies, 95),
        percentile(&latencies, 99)
    );
    io::stderr().lock().write_all(line.as_bytes())?;
    Ok(())
}

#[test]
fn a_tenant_request_needs_that_tenants_own_key() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let beta = issue_key(&state, "beta")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let wrong = format!("{acme}x");
    for (key, why) in [
        (None, "no key"),
        (Some(beta.as_str()), "another tenant's key"),
        (Some(wrong.as_str()), "a near key"),
        (Some("lk_"), "the bare prefix"),
    ] {
        assert_eq!(
            get(addr, ACME_PROBE, key)?,
            (401, String::from(UNKNOWN)),
            "{why} is refused at the edge"
        );
    }
    assert_eq!(
        get(addr, "/t/acme/whoami", Some(&acme))?,
        (200, String::from("{\"principal\":\"acme\"}")),
        "the key names its tenant to the route"
    );
    assert_eq!(
        get(addr, "/t/unkeyed/healthz", Some(&acme))?.0,
        401,
        "a tenant with no key admits no one"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean after refusals: {stderr}");
    Ok(())
}

#[test]
fn issuing_again_rotates_the_key() -> TestResult {
    let state = fresh_state_dir()?;
    let first = issue_key(&state, "acme")?;
    let second = issue_key(&state, "acme")?;
    assert_ne!(first, second, "every issue draws a new key");
    assert!(
        second.starts_with("lk_") && second.len() == 67,
        "a key is lk_ and 64 hex: {second}"
    );
    let mut serving = start_on(&state)?;
    assert_eq!(
        get(serving.addr(), ACME_PROBE, Some(&first))?.0,
        401,
        "the old key is dead"
    );
    assert_eq!(
        get(serving.addr(), ACME_PROBE, Some(&second))?.0,
        200,
        "the new key serves"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean: {stderr}");
    Ok(())
}

#[test]
fn sigterm_and_sigint_drain_and_exit_zero() -> TestResult {
    // A Ctrl-C reaches every process of a console there, so none is sent to one host alone.
    let signals: &[&str] = if cfg!(windows) {
        &["TERM"]
    } else {
        &["TERM", "INT"]
    };
    for &signal in signals {
        let (mut serving, key, _state) = start()?;
        assert_eq!(
            get(serving.addr(), ACME_PROBE, Some(&key))?.0,
            200,
            "serving before SIG{signal}"
        );
        let addr = serving.addr();
        let (status, stderr) = serving.signal_and_wait(signal)?;
        assert!(status.success(), "SIG{signal} exits 0: {status}, {stderr}");
        assert!(
            TcpStream::connect(addr).is_err(),
            "after SIG{signal} nothing accepts on {addr}"
        );
    }
    Ok(())
}

#[test]
fn a_kill_9_leaves_the_port_and_the_keys_for_the_next_start() -> TestResult {
    let (mut first, key, state) = start()?;
    let addr = first.addr();
    assert_eq!(
        get(addr, ACME_PROBE, Some(&key))?.0,
        200,
        "the first host serves"
    );
    let (status, _) = first.signal_and_wait("KILL")?;
    assert!(!status.success(), "kill -9 is not a clean exit: {status}");
    let pinned = addr.to_string();
    let dir = state.display().to_string();
    let mut second = Serving::start(&[
        ("LARRY_SERVE_ADDR", pinned.as_str()),
        ("LARRY_STATE_DIR", dir.as_str()),
    ])?;
    assert_eq!(
        second.addr(),
        addr,
        "the second host binds the same address"
    );
    assert_eq!(
        get(addr, ACME_PROBE, Some(&key))?,
        (200, probe_body()),
        "the restarted host serves the same key"
    );
    let (status, stderr) = second.signal_and_wait("TERM")?;
    assert!(status.success(), "the second host stops clean: {stderr}");
    Ok(())
}

#[test]
fn a_body_past_the_ceiling_is_refused_at_the_edge() -> TestResult {
    let (mut serving, key, _state) = start()?;
    let oversize = vec![b'x'; BODY_CEILING.saturating_add(1)];
    let (status, body) = exchange(serving.addr(), "GET", ACME_PROBE, &oversize, Some(&key))?;
    assert_eq!(status, 413, "one byte past 1 MiB is 413: {body}");
    assert_eq!(
        get(serving.addr(), ACME_PROBE, Some(&key))?.0,
        200,
        "the host serves on after refusing it"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean after a refusal: {stderr}");
    Ok(())
}

#[test]
fn a_bad_address_is_refused_before_binding() -> TestResult {
    for value in ["localhost:8787", "", "127.0.0.1"] {
        let refused = Serving::start(&[("LARRY_SERVE_ADDR", value)]);
        let message = match refused {
            Ok(_) => return Err(format!("{value:?} was served").into()),
            Err(error) => error.to_string(),
        };
        assert!(
            message.contains(EXIT_ONE)
                && message.contains(&format!("LARRY_SERVE_ADDR={value:?} is not an IP address")),
            "{value:?} is refused naming itself, exit 1: {message}"
        );
    }
    Ok(())
}

#[test]
fn no_state_directory_is_refused_before_binding() -> TestResult {
    let refused = Serving::start(&[("LARRY_SERVE_ADDR", "127.0.0.1:0")]);
    let message = match refused {
        Ok(_) => return Err("a host with no key store was served".into()),
        Err(error) => error.to_string(),
    };
    assert!(
        message.contains(EXIT_ONE) && message.contains("LARRY_STATE_DIR"),
        "no state directory is refused naming it, exit 1: {message}"
    );
    Ok(())
}

#[test]
fn a_bad_tenant_name_gets_no_key() -> TestResult {
    let state = fresh_state_dir()?;
    let past = "a".repeat(65);
    for name in ["", "a.b", "a b", past.as_str()] {
        let mut keyed = Command::new(env!("CARGO_BIN_EXE_larry"));
        keyed
            .args(["serve", "key", name])
            .env_clear()
            .env("LARRY_STATE_DIR", &*state)
            .stdin(Stdio::null());
        journal_key::keyed_command(&mut keyed, &[("LARRY_STATE_DIR", state.path().as_os_str())])?;
        coverage::forward(&mut keyed);
        let output = keyed.output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{name:?} exits 1: {stderr}");
        assert!(output.stdout.is_empty(), "{name:?} prints no key");
        assert!(
            stderr.contains("is not a tenant name"),
            "{name:?} is named: {stderr}"
        );
    }
    Ok(())
}

#[test]
fn a_taken_port_is_refused_with_its_address() -> TestResult {
    let state = fresh_state_dir()?;
    let dir = state.display().to_string();
    let holder = TcpListener::bind("127.0.0.1:0")?;
    let taken = holder.local_addr()?.to_string();
    let refused = Serving::start(&[
        ("LARRY_SERVE_ADDR", taken.as_str()),
        ("LARRY_STATE_DIR", dir.as_str()),
    ]);
    let message = match refused {
        Ok(_) => return Err(format!("{taken} was served twice").into()),
        Err(error) => error.to_string(),
    };
    assert!(
        message.contains(EXIT_ONE) && message.contains(&format!("cannot bind {taken}")),
        "a taken port is refused naming it, exit 1: {message}"
    );
    Ok(())
}

/// `probes` keyed requests for `path` over fresh connections, each answered `status`;
/// their latencies.
fn timed_probes(
    addr: SocketAddr,
    path: &str,
    key: &str,
    probes: usize,
    status: u16,
) -> Result<Vec<Duration>, Box<dyn Error>> {
    let mut latencies = Vec::with_capacity(probes);
    for round in 0..probes {
        let started = Instant::now();
        let (answered, _) = get(addr, path, Some(key))?;
        latencies.push(started.elapsed());
        assert_eq!(answered, status, "probe {round} of {path} answers {status}");
    }
    Ok(latencies)
}

/// One labelled line of nearest-rank p50, p95 and p99 over `latencies`.
fn percentile_line(label: &str, mut latencies: Vec<Duration>) -> String {
    latencies.sort_unstable();
    format!(
        "{label} over {} requests: p50 {:?} p95 {:?} p99 {:?}\n",
        latencies.len(),
        percentile(&latencies, 50),
        percentile(&latencies, 95),
        percentile(&latencies, 99)
    )
}

/// The edge has no TLS, so a bearer key sent off loopback goes in clear (CWE-319,
/// RFC 6750 section 5.3): no setting opens such a bind.
#[test]
fn a_non_loopback_bind_is_refused_with_no_opt_in() -> TestResult {
    let state = fresh_state_dir()?;
    let dir = state.display().to_string();
    for addr in ["0.0.0.0:0", "[::]:0", "[::ffff:127.0.0.1]:0"] {
        for flag in [None, Some("1"), Some("true"), Some("")] {
            let mut env = vec![
                ("LARRY_SERVE_ADDR", addr),
                ("LARRY_STATE_DIR", dir.as_str()),
            ];
            env.extend(flag.map(|value| ("LARRY_SERVE_PLAINTEXT", value)));
            let message = refusal(Serving::start(&env), &format!("{addr} with {flag:?}"))?;
            assert!(
                message.contains(EXIT_ONE)
                    && message.contains(&format!("{addr} is not loopback"))
                    && message.contains("with no opt-in"),
                "{addr} with {flag:?} is refused naming the address, exit 1: {message}"
            );
        }
    }
    let mut loopback = start_at("127.0.0.1:0", &state)?;
    assert_eq!(
        get(loopback.addr(), "/healthz", None)?,
        (200, String::from("ok")),
        "loopback serves"
    );
    let (status, stderr) = loopback.signal_and_wait("TERM")?;
    assert!(status.success(), "the loopback host stops clean: {stderr}");
    Ok(())
}

#[test]
fn a_revoked_key_gets_401_on_its_next_request_with_no_restart() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let beta = issue_key(&state, "beta")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let before = timed_probes(addr, ACME_PROBE, &acme, REVOKE_PROBES, 200)?;
    let revoked = revoke(&state, "acme")?;
    assert!(
        revoked.status.success(),
        "the revoke exits 0: {}",
        String::from_utf8_lossy(&revoked.stderr)
    );
    // Windows has no SIGHUP: the host reads the revoke by itself at its next look (ADR 0275).
    if cfg!(unix) {
        assert_eq!(
            get(addr, ACME_PROBE, Some(&acme))?.0,
            200,
            "the running host keeps the key until it reads the store on SIGHUP"
        );
    }
    serving.read_command()?;
    let ack = serving.next_line()?;
    let printed: Value = json::from_str(&ack)?;
    assert_eq!(
        printed.get("reloaded").and_then(Value::as_bool),
        Some(true),
        "the reload acknowledges on stdout: {ack}"
    );
    assert_eq!(
        get(addr, ACME_PROBE, Some(&acme))?,
        (401, String::from(UNKNOWN)),
        "the revoked key gets 401 on its next request"
    );
    let after = timed_probes(addr, "/t/beta/healthz", &beta, REVOKE_PROBES, 200)?;
    let mut report = percentile_line("acme keyed probes before the revoke", before);
    report.push_str(&percentile_line(
        "beta keyed probes after the reload",
        after,
    ));
    io::stderr().lock().write_all(report.as_bytes())?;
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean after the reload: {stderr}");
    Ok(())
}

#[test]
fn a_revoke_of_an_unkeyed_tenant_is_refused() -> TestResult {
    let state = fresh_state_dir()?;
    issue_key(&state, "acme")?;
    let output = revoke(&state, "ghost")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "a refused revoke prints no line");
    assert!(
        stderr.contains("\"ghost\" holds no key to revoke"),
        "the refusal names the tenant: {stderr}"
    );
    Ok(())
}

#[test]
fn a_revoke_survives_a_hard_kill_and_restart() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut first = start_on(&state)?;
    let addr = first.addr();
    assert_eq!(
        get(addr, ACME_PROBE, Some(&acme))?.0,
        200,
        "the first host serves the key"
    );
    let revoked = revoke(&state, "acme")?;
    assert!(revoked.status.success(), "the revoke exits 0");
    let (status, _) = first.signal_and_wait("KILL")?;
    assert!(!status.success(), "kill -9 is not a clean exit: {status}");
    let mut second = start_at(&addr.to_string(), &state)?;
    assert_eq!(
        get(addr, ACME_PROBE, Some(&acme))?,
        (401, String::from(UNKNOWN)),
        "the restarted host reads the revoke from executor.db"
    );
    let (status, stderr) = second.signal_and_wait("TERM")?;
    assert!(status.success(), "the second host stops clean: {stderr}");
    Ok(())
}

#[test]
fn a_key_store_past_the_cap_refuses_startup() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    fill_key_store(&state, 0, KEY_CAP)?;
    let message = refusal(start_at("127.0.0.1:0", &state), "a store past the cap")?;
    assert!(
        message.contains(EXIT_ONE) && message.contains("65537") && message.contains("65536"),
        "startup is refused naming the count and the cap, exit 1: {message}"
    );
    let removed = revoke(&state, "tenant-0")?;
    assert!(
        removed.status.success(),
        "one revoke brings the store to the cap"
    );
    let mut serving = start_on(&state)?;
    assert_eq!(
        get(serving.addr(), ACME_PROBE, Some(&acme))?.0,
        200,
        "at the cap the host starts and serves"
    );
    let (status, stderr) = serving.signal_and_wait("TERM")?;
    assert!(status.success(), "stops clean at the cap: {stderr}");
    Ok(())
}

/// A closed log pipe must not stop the host (larry#338): when a SIGHUP reload line
/// cannot be written, `larry serve` reports it on stderr and keeps serving.
#[test]
fn a_reload_whose_log_line_fails_keeps_serving_and_reports_on_stderr() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let mut serve = Command::new(env!("CARGO_BIN_EXE_larry"));
    serve
        .arg("serve")
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .env("LARRY_SERVE_ADDR", "127.0.0.1:0")
        .env("LARRY_STATE_DIR", state.path())
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::system_env::keep(&mut serve);
    journal_key::keyed_command(&mut serve, &[("LARRY_STATE_DIR", state.path().as_os_str())])?;
    coverage::forward(&mut serve);
    #[cfg(windows)]
    crate::host_stop::stoppable(&mut serve, false);
    let mut child = Larry::spawn(&mut serve)?;
    let stdout = child.stdout.take().ok_or("stdout was not piped")?;
    let mut serving = String::new();
    {
        let mut reader = BufReader::new(stdout);
        reader.read_line(&mut serving)?;
    } // Dropping the reader closes the host's log pipe.
    if serving.is_empty() {
        let ended = child.wait_with_output()?;
        let stderr = String::from_utf8_lossy(&ended.stderr);
        return Err(format!("no serving line: {}, {stderr}", ended.status).into());
    }
    let printed: Value = json::from_str(serving.trim_end())?;
    let addr: SocketAddr = printed
        .get("serving")
        .and_then(Value::as_str)
        .ok_or("the serving line names its address")?
        .strip_prefix("http://")
        .ok_or("the serving address is http")?
        .parse()?;
    read_again(child.id(), &state)?;
    let mut log = BufReader::new(child.stderr.take().ok_or("stderr was not piped")?);
    let mut report = String::new();
    log.read_line(&mut report)?;
    assert!(
        report.contains("reload line could not be written"),
        "the failed reload line is reported on stderr: {report:?}"
    );
    assert_eq!(
        get(addr, "/healthz", None)?.0,
        200,
        "the host keeps serving after the failed print"
    );
    assert_eq!(
        get(addr, ACME_PROBE, Some(&key))?,
        (200, probe_body()),
        "the reload's failure changed no key"
    );
    send_signal(child.id(), "TERM")?;
    assert_eq!(child.wait()?.code(), Some(0), "a stop still exits 0");
    Ok(())
}
