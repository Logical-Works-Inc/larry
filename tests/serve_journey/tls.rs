//! `larry serve` over TLS through the shipped binary (larry#505).
//!
//! Source: RFC 6750 section 5.3 (a bearer token is sent only over TLS), RFC 8446 (TLS 1.3 and
//! `close_notify`), CWE-319 (cleartext transmission), CWE-400 (peers that hold or flood
//! connections), CWE-295 and CWE-312 (a refused certificate never prints the key). Requirement
//! proved: with a certificate and key, a bearer request off loopback succeeds over TLS and a
//! plaintext request to the same port gets no answer; material that cannot be used is one typed
//! line and exit 1; hostile connections, a stop, a kill -9 and 10,000 requests leave the host
//! answering as before.

use std::error::Error;
use std::io::{self, Read as _, Write as _};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use lgwks_std::json::{self, Value};
use lgwks_std::seeded::Seeded;

use super::pki::Pki;
use super::tls_client::{TlsClient, config};
use super::{percentile, refusal};
use crate::serve_cli::{EXIT_ONE, Serving, TempDir, fresh_state_dir, get, issue_key, probe_body};

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The probe path of the tenant these journeys key.
const PROBE: &str = "/t/acme/healthz";

/// The certificate and key variables.
pub(crate) const CERT_VAR: &str = "LARRY_SERVE_TLS_CERT";
/// The private key variable.
pub(crate) const KEY_VAR: &str = "LARRY_SERVE_TLS_KEY";

/// Requests each load column sends: 10,000 on the Linux build box, 1,000 elsewhere.
const LOAD: usize = if cfg!(target_os = "linux") {
    10_000
} else {
    1_000
};

/// Client threads in the load journey.
const CLIENTS: usize = 32;

/// A keyed state directory, an authority and a TLS host on every interface.
struct Host {
    /// The running host.
    serving: Serving,
    /// `acme`'s bearer key.
    key: String,
    /// The certificate files.
    pki: Pki,
    /// The state directory, which also holds the certificate files.
    state: TempDir,
}

impl Host {
    /// A fresh TLS host on every interface, the bind plaintext is refused on.
    fn start() -> Result<Self, Box<dyn Error>> {
        let state = fresh_state_dir()?;
        let key = issue_key(&state, "acme")?;
        let pki = Pki::in_dir(&state, "pki")?;
        let serving = start_tls("0.0.0.0:0", &state, &pki.cert, &pki.key)?;
        Ok(Self {
            serving,
            key,
            pki,
            state,
        })
    }

    /// Where a client on this machine reaches the host.
    fn reach(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.serving.addr().port()))
    }

    /// Stops the host with SIGTERM: it exits 0 and prints no error. The event lines these tests
    /// never read are drained first, so the bounded writer finishes and the stop reports no line
    /// it could not write (larry#930).
    fn stop(&mut self) -> Result<(), Box<dyn Error>> {
        stop_serving(&mut self.serving)
    }
}

/// Stops `serving` with SIGTERM after its event lines are read: it exits 0 and prints no error.
pub(crate) fn stop_serving(serving: &mut Serving) -> Result<(), Box<dyn Error>> {
    serving.signal("TERM")?;
    while serving.next_raw_line().is_ok() {}
    let (status, stderr) = serving.wait()?;
    assert!(status.success(), "SIGTERM exits 0: {status}, {stderr}");
    assert!(stderr.is_empty(), "a clean stop prints no error: {stderr}");
    Ok(())
}

/// A TLS host over `state` on `addr` with the files at `cert` and `key`.
pub(crate) fn start_tls(
    addr: &str,
    state: &Path,
    cert: &Path,
    key: &Path,
) -> Result<Serving, Box<dyn Error>> {
    let dir = state.display().to_string();
    let cert = cert.display().to_string();
    let key = key.display().to_string();
    Serving::start(&[
        ("LARRY_SERVE_ADDR", addr),
        ("LARRY_STATE_DIR", dir.as_str()),
        (CERT_VAR, cert.as_str()),
        (KEY_VAR, key.as_str()),
    ])
}

/// `curl --cacert authority` for `path` on `addr` with `key`: its exit, status and body.
fn curl(
    authority: &Path,
    addr: SocketAddr,
    path: &str,
    key: &str,
) -> Result<(bool, String), Box<dyn Error>> {
    let mut curl = Command::new("curl");
    // The system's own TLS there asks who revoked the certificate, which nobody publishes.
    #[cfg(windows)]
    curl.arg("--ssl-no-revoke");
    let output = curl
        .args([
            "--silent",
            "--show-error",
            "--max-time",
            "20",
            "--noproxy",
            "*",
        ])
        .arg("--cacert")
        .arg(authority)
        .args(["--header", &format!("authorization: Bearer {key}")])
        .args(["--write-out", " %{http_code}"])
        .arg(format!("https://{addr}{path}"))
        .stdin(Stdio::null())
        .output()?;
    Ok((output.status.success(), String::from_utf8(output.stdout)?))
}

#[test]
fn a_bearer_request_succeeds_over_tls_and_plaintext_on_that_port_fails() -> TestResult {
    let mut host = Host::start()?;
    let answered = curl(&host.pki.authority, host.reach(), PROBE, &host.key)?;
    assert_eq!(
        answered,
        (true, format!("{} 200", probe_body())),
        "the bearer request succeeds over TLS"
    );
    let plain = get(host.reach(), PROBE, Some(&host.key));
    assert!(
        plain.is_err(),
        "a plaintext request to the same port gets no answer: {plain:?}"
    );
    let refused = curl(&host.pki.authority, host.reach(), PROBE, "lk_wrong")?;
    assert_eq!(
        refused,
        (true, String::from("name yourself 401")),
        "a wrong key over TLS is refused as before"
    );
    let served: Value = json::from_str(&host.serving.next_raw_line()?)?;
    assert_eq!(
        served.get("event"),
        Some(&Value::from("served")),
        "a request over TLS is one event line, as in plaintext"
    );
    host.stop()?;
    Ok(())
}

/// The standard error of a start with `env` over `state` that must be refused: exit 1 and one
/// line starting `serve: `.
pub(crate) fn one_refusal(state: &Path, env: &[(&str, &Path)]) -> Result<String, Box<dyn Error>> {
    let dir = state.display().to_string();
    let paths: Vec<(&str, String)> = env
        .iter()
        .map(|pair| (pair.0, pair.1.display().to_string()))
        .collect();
    let mut vars = vec![
        ("LARRY_SERVE_ADDR", "127.0.0.1:0"),
        ("LARRY_STATE_DIR", dir.as_str()),
    ];
    vars.extend(paths.iter().map(|pair| (pair.0, pair.1.as_str())));
    let message = refusal(Serving::start(&vars), "unusable TLS material")?;
    let line = message
        .split_once(&format!("{EXIT_ONE}, "))
        .and_then(|(_, rest)| rest.split_once("; reader:"))
        .ok_or_else(|| format!("not an exit 1 refusal: {message}"))?
        .0
        .trim_end();
    assert!(
        line.starts_with("serve: ") && !line.contains('\n'),
        "one typed line: {line:?}"
    );
    Ok(String::from(line))
}

#[test]
fn a_certificate_or_key_that_cannot_be_used_is_one_typed_line_and_exit_one() -> TestResult {
    let state = fresh_state_dir()?;
    let good = Pki::in_dir(&state, "good")?;
    let other = Pki::in_dir(&state, "other")?;
    let absent = state.join("absent.pem");
    let garbage = state.join("garbage.pem");
    std::fs::write(&garbage, b"not a certificate\n")?;
    // A key whose armour is the real one around a body that is not base64.
    let secret = std::fs::read_to_string(&good.key)?;
    let torn = state.join("torn.pem");
    let (first, last) = secret
        .lines()
        .next()
        .zip(secret.lines().last())
        .ok_or("the key has its armour lines")?;
    std::fs::write(&torn, format!("{first}\n!!torn!!\n{last}\n"))?;
    let huge = state.join("huge.pem");
    std::fs::write(&huge, vec![b'x'; 262_145])?;
    // No path of a file names a FIFO on Windows, and a directory opens for nobody there.
    let fifo = state.join("fifo.pem");
    #[cfg(unix)]
    assert!(
        Command::new("mkfifo").arg(&fifo).status()?.success(),
        "a FIFO is made"
    );
    let (directory, piped) = if cfg!(windows) {
        ("cannot be read", "cannot be read")
    } else {
        ("is not a regular file", "is not a regular file")
    };
    let (cert, key) = (good.cert.as_path(), good.key.as_path());
    let cases: [(&Path, &Path, &str); 11] = [
        (&absent, key, "LARRY_SERVE_TLS_CERT=\""),
        (cert, &absent, "cannot be read"),
        (&state, key, directory),
        (cert, &fifo, piped),
        (&garbage, key, "holds no PEM certificate"),
        (key, key, "holds no PEM certificate"),
        (cert, &garbage, "holds no PEM private key"),
        (cert, cert, "holds no PEM private key"),
        (cert, &torn, "the private key is not well-formed"),
        (&huge, key, "is larger than 262144 bytes"),
        (cert, &other.key, "certificate and key are refused"),
    ];
    for (cert, key, expected) in cases {
        let line = one_refusal(&state, &[(CERT_VAR, cert), (KEY_VAR, key)])?;
        assert!(line.contains(expected), "{expected}: {line}");
        for part in secret.lines().filter(|part| !part.starts_with("-----")) {
            assert!(!line.contains(part), "no key byte is printed: {line}");
        }
    }
    for (set, path, unset) in [(CERT_VAR, cert, KEY_VAR), (KEY_VAR, key, CERT_VAR)] {
        let line = one_refusal(&state, &[(set, path)])?;
        assert_eq!(
            line,
            format!("serve: {set} is set and {unset} is not; TLS needs both"),
            "half a pair is refused, on loopback too"
        );
    }
    Ok(())
}

#[test]
fn a_stop_ends_open_sessions_with_close_notify_and_exits_zero() -> TestResult {
    let mut host = Host::start()?;
    let client = config(&host.pki.authority)?;
    let mut sessions = Vec::new();
    for _ in 0..3 {
        let mut session = TlsClient::connect(&client, host.reach())?;
        assert_eq!(
            session.get(PROBE, &host.key)?,
            (200, probe_body()),
            "the session answers"
        );
        assert_eq!(
            session.get(PROBE, &host.key)?,
            (200, probe_body()),
            "and answers again on the same connection"
        );
        sessions.push(session);
    }
    let mut silent = TcpStream::connect(host.reach())?;
    silent.set_read_timeout(Some(Duration::from_secs(20)))?;
    // A request after it proves the host took the silent connection first.
    assert!(
        curl(&host.pki.authority, host.reach(), PROBE, &host.key)?.0,
        "a later client is served"
    );
    host.stop()?;
    for mut session in sessions {
        assert_eq!(
            session.until_closed()?,
            0,
            "an idle session ends with close_notify"
        );
    }
    assert_eq!(
        silent.read(&mut [0; 1])?,
        0,
        "a connection that never spoke is closed"
    );
    Ok(())
}

/// Sends `bytes` in plaintext, ends the sending side and reads until the host closes.
fn throw(addr: SocketAddr, bytes: &[u8]) -> io::Result<()> {
    let mut socket = TcpStream::connect(addr)?;
    socket.set_read_timeout(Some(Duration::from_secs(20)))?;
    socket.write_all(bytes)?;
    socket.shutdown(Shutdown::Write)?;
    match socket.read_to_end(&mut Vec::new()) {
        Ok(_) => Ok(()),
        // The host closed with bytes of ours unread, which resets the socket.
        Err(cause)
            if matches!(
                cause.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
            ) =>
        {
            Ok(())
        }
        Err(cause) => Err(cause),
    }
}

#[test]
fn seeded_hostile_connections_leave_the_host_answering() -> TestResult {
    let mut host = Host::start()?;
    let client = config(&host.pki.authority)?;
    let mut rng = Seeded::from_seed(0x7157_0505);
    for round in 0..64_u32 {
        match rng.index(5)? {
            0 => {
                let mut noise = vec![0; rng.index(2_000)?.saturating_add(8)];
                for byte in &mut noise {
                    *byte = u8::try_from(rng.index(256)?)?;
                }
                // A first byte no TLS record has.
                noise.insert(0, 0);
                throw(host.reach(), &noise)?;
            }
            1 => {
                throw(host.reach(), b"GET / HTTP/1.1\r\nhost: x\r\n\r\n")?;
            }
            2 => {
                throw(host.reach(), b"")?;
            }
            3 => {
                // A handshake record cut short.
                throw(
                    host.reach(),
                    b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03",
                )?;
            }
            _ => {
                let mut session = TlsClient::connect(&client, host.reach())?;
                session.shake()?;
                session.close()?;
                session.until_closed()?;
            }
        }
        if round.is_multiple_of(8) {
            let mut session = TlsClient::connect(&client, host.reach())?;
            assert_eq!(
                session.get(PROBE, &host.key)?,
                (200, probe_body()),
                "round {round}: the host still answers"
            );
            session.close()?;
            session.stop_sending()?;
            session.until_closed()?;
        }
    }
    host.stop()?;
    Ok(())
}

#[test]
fn a_killed_host_serves_tls_again_on_the_same_port() -> TestResult {
    let mut host = Host::start()?;
    let client = config(&host.pki.authority)?;
    let mut held = TlsClient::connect(&client, host.reach())?;
    assert_eq!(
        held.get(PROBE, &host.key)?,
        (200, probe_body()),
        "before the kill"
    );
    let port = host.reach().port();
    host.serving.signal_and_wait("KILL")?;
    assert!(
        held.get(PROBE, &host.key).is_err(),
        "the killed host's session is gone"
    );
    host.serving = start_tls(
        &format!("0.0.0.0:{port}"),
        &host.state,
        &host.pki.cert,
        &host.pki.key,
    )?;
    let mut after = TlsClient::connect(&client, host.reach())?;
    assert_eq!(
        after.get(PROBE, &host.key)?,
        (200, probe_body()),
        "after the restart"
    );
    Ok(())
}

/// The peak resident set of process `pid`, as Linux reports it; off Linux there is no
/// status file and the peak is not read.
fn peak_resident(pid: u32) -> Result<String, Box<dyn Error>> {
    if !cfg!(target_os = "linux") {
        return Ok(String::from("not read off Linux"));
    }
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
    let peak = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .ok_or("the status names its peak resident set")?;
    Ok(String::from(peak.trim()))
}

/// One load column printed under `name`: [`LOAD`] probes over [`CLIENTS`] threads, each thread
/// asking through its own `S`, which starts empty. Every probe must answer 200.
fn column<S: Default>(
    name: &str,
    ask: impl Fn(&mut S) -> io::Result<(u16, String)> + Sync,
) -> TestResult {
    let each = LOAD.div_ceil(CLIENTS);
    let started = Instant::now();
    let ask = &ask;
    let mut latencies = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..CLIENTS)
            .map(|worker| {
                scope.spawn(move || -> io::Result<Vec<Duration>> {
                    let share = each.min(LOAD.saturating_sub(worker.saturating_mul(each)));
                    let mut samples = Vec::with_capacity(share);
                    let mut held = S::default();
                    for _ in 0..share {
                        let asked = Instant::now();
                        let answer = ask(&mut held)?;
                        if answer != (200, probe_body()) {
                            return Err(io::Error::other(format!("a wrong answer: {answer:?}")));
                        }
                        samples.push(asked.elapsed());
                    }
                    Ok(samples)
                })
            })
            .collect();
        let mut all = Vec::with_capacity(LOAD);
        for worker in workers {
            let samples = worker
                .join()
                .map_err(|panic| io::Error::other(format!("a client panicked: {panic:?}")))??;
            all.extend(samples);
        }
        io::Result::Ok(all)
    })?;
    let took = started.elapsed();
    latencies.sort_unstable();
    assert_eq!(latencies.len(), LOAD, "{name}: every request answered");
    writeln!(
        io::stdout().lock(),
        "serve load, {name}: {LOAD} requests, {CLIENTS} clients, 0 errors, p50 {:?}, p95 {:?}, p99 {:?}, {took:?} in all",
        percentile(&latencies, 50),
        percentile(&latencies, 95),
        percentile(&latencies, 99),
    )?;
    Ok(())
}

#[test]
fn ten_thousand_requests_over_tls_all_answer() -> TestResult {
    // The baseline: the same load on a plaintext loopback host.
    let (mut plain, plain_key, _plain_state) = super::start()?;
    let plain_addr = plain.addr();
    column("plaintext, a connection each", |_: &mut ()| {
        get(plain_addr, PROBE, Some(&plain_key))
            .map_err(|cause| io::Error::other(cause.to_string()))
    })?;
    writeln!(
        io::stdout().lock(),
        "serve load, plaintext: host peak resident {}",
        peak_resident(plain.pid)?
    )?;
    plain.signal_and_wait("TERM")?;

    let mut host = Host::start()?;
    let client = config(&host.pki.authority)?;
    let addr = host.reach();
    column("TLS, a handshake each", |_: &mut ()| {
        TlsClient::connect(&client, addr)?.get(PROBE, &host.key)
    })?;
    column("TLS, kept alive", |held: &mut Option<TlsClient>| {
        let session = match *held {
            Some(ref mut session) => session,
            None => held.insert(TlsClient::connect(&client, addr)?),
        };
        session.get(PROBE, &host.key)
    })?;
    writeln!(
        io::stdout().lock(),
        "serve load, TLS: host peak resident {}",
        peak_resident(host.serving.pid)?
    )?;
    host.stop()?;
    Ok(())
}
