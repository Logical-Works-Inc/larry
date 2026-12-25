//! A module of `serve_journey`: a stop that meets a request still under way, a second stop, a console
//! that closes, and key commands beside a host whose system has no SIGHUP (larry#1091, ADR 0275).
//!
//! Source: the drain an orchestrator's SIGTERM asks for, Microsoft's `HandlerRoutine` (a console that
//! closes leaves its processes about five seconds) and CWE-613 (a credential that outlives its
//! removal). Requirement proved: a second stop cuts nothing the first one drains; on Windows a
//! closed console stops the host as Ctrl-Break does, and its totals are out before the system kills
//! it beside a request that never ends; and there a new, a rotated and a revoked key are taken up
//! with no signal, each command with one line at most.

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

#[cfg(windows)]
use super::ACME_PROBE;
#[cfg(windows)]
use super::serve_cli::issue_key;
use super::serve_cli::{fresh_state_dir, get};
use super::{TestResult, start_on};

/// How long an answer may take: a bound on a hung host, never a pace.
const WITHIN: Duration = Duration::from_secs(20);

/// The first part of a request that the host has begun to read. A probe answered after it shows that
/// the host took this connection first. It has twenty seconds to end its head, so what sends
/// the stop is up before it begins.
fn begin(addr: SocketAddr) -> Result<TcpStream, Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(WITHIN))?;
    stream.write_all(b"GET /healthz HTTP/1.1\r\n")?;
    assert_eq!(get(addr, "/healthz", None)?.0, 200);
    Ok(stream)
}

/// How long the host must outlive a second stop. A host that hears it with nobody waiting for it is
/// ended at once, and its client's read with it.
const HELD: Duration = Duration::from_secs(2);

/// The host is told to stop twice while a client is in the middle of its request. The request holds
/// the drain past the second stop, and then has its answer, and the host exits 0. On Windows the
/// event lands some time after it is sent, so the client first sees the host stay for [`HELD`];
/// `a_console_closed_during_a_drain_says_the_totals_and_cuts_no_answer` shows the order.
#[test]
fn a_second_stop_cuts_nothing_the_first_one_drains() -> TestResult {
    let state = fresh_state_dir()?;
    let mut host = start_on(&state)?;
    let addr = host.addr();
    #[cfg(windows)]
    crate::host_stop::ready()?;
    let mut client = begin(addr)?;
    host.signal("TERM")?;
    // The first stop has landed once nothing accepts any more.
    while TcpStream::connect(addr).is_ok() {
        std::thread::yield_now();
    }
    host.signal("TERM")?;
    client.set_read_timeout(Some(HELD))?;
    let held = client.read(&mut [0]).map_err(|cause| cause.kind());
    assert!(
        matches!(held, Err(ErrorKind::WouldBlock | ErrorKind::TimedOut)),
        "the drain is held past the second stop: {held:?}"
    );
    client.set_read_timeout(Some(WITHIN))?;
    client.write_all(b"host: larry\r\nconnection: close\r\n\r\n")?;
    let mut answer = String::new();
    client.read_to_string(&mut answer)?;
    // A host on its way out answers its health probe so, which is an answer and no cut connection.
    assert!(
        answer.starts_with("HTTP/1.1 503") && answer.ends_with("stopping"),
        "{answer:?}"
    );
    let (status, stderr) = host.wait()?;
    assert!(status.success(), "the drain ends clean: {status}, {stderr}");
    Ok(())
}

/// The state directory's setting and a free loopback port, for a host with a console of its own.
#[cfg(windows)]
fn in_a_console(
    state: &std::path::Path,
) -> Result<super::serve_cli::Serving, Box<dyn std::error::Error>> {
    let dir = state.display().to_string();
    super::serve_cli::Serving::start_in_a_console(&[
        ("LARRY_SERVE_ADDR", "127.0.0.1:0"),
        ("LARRY_STATE_DIR", dir.as_str()),
    ])
}

/// The window of the host's console closes: the host drains, says its totals and exits 0.
#[cfg(windows)]
#[test]
fn a_closed_console_drains_the_host_and_exits_zero() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let mut host = in_a_console(&state)?;
    let addr = host.addr();
    assert_eq!(get(addr, ACME_PROBE, Some(&key))?.0, 200);
    host.close_console()?;
    let said = until_totals(&mut host)?;
    assert!(
        said.contains("\"/healthz\""),
        "the probe is counted: {said}"
    );
    let (status, stderr) = host.wait()?;
    assert!(status.success(), "a closed console: {status}, {stderr}");
    assert!(stderr.is_empty(), "a clean stop prints nothing: {stderr}");
    assert!(
        TcpStream::connect(addr).is_err(),
        "nothing accepts on {addr}"
    );
    Ok(())
}

/// The console closes beside a client that never ends its request. The drain would wait for it until
/// the system kills the host, so the totals are said before that; the next host over the same store
/// admits the same key.
#[cfg(windows)]
#[test]
fn a_closed_console_says_the_totals_before_the_system_kills_the_host() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let mut host = in_a_console(&state)?;
    #[cfg(windows)]
    crate::host_stop::ready()?;
    let client = begin(host.addr())?;
    host.close_console()?;
    until_totals(&mut host)?;
    let (status, _) = host.wait()?;
    assert!(!status.success(), "the request never ended: {status}");
    drop(client);
    let mut next = start_on(&state)?;
    assert_eq!(get(next.addr(), ACME_PROBE, Some(&key))?.0, 200);
    assert!(next.signal_and_wait("TERM")?.0.success());
    Ok(())
}

/// Two Ctrl-Breaks and then the console's close, beside a client in the middle of its request. The
/// totals come while the request is still open, so the host heard the close although it was draining,
/// and the second Ctrl-Break, sent before it, had not ended the host. Then the client has its answer,
/// the host exits 0 inside the time Windows leaves it, and the totals were said once.
#[cfg(windows)]
#[test]
fn a_console_closed_during_a_drain_says_the_totals_and_cuts_no_answer() -> TestResult {
    let state = fresh_state_dir()?;
    let mut host = in_a_console(&state)?;
    let addr = host.addr();
    #[cfg(windows)]
    crate::host_stop::ready()?;
    let mut client = begin(addr)?;
    host.signal("TERM")?;
    while TcpStream::connect(addr).is_ok() {
        std::thread::yield_now();
    }
    host.signal("TERM")?;
    host.close_console()?;
    until_totals(&mut host)?;
    client.write_all(b"host: larry\r\nconnection: close\r\n\r\n")?;
    let mut answer = String::new();
    client.read_to_string(&mut answer)?;
    assert!(answer.ends_with("stopping"), "{answer:?}");
    let (status, stderr) = host.wait()?;
    assert!(status.success(), "the drain ends clean: {status}, {stderr}");
    while let Ok(line) = host.next_raw_line() {
        assert!(!line.contains("\"request_totals\""), "said twice: {line}");
    }
    Ok(())
}

/// The host's next `request_totals` line, past the lines before it.
#[cfg(windows)]
fn until_totals(
    host: &mut super::serve_cli::Serving,
) -> Result<String, Box<dyn std::error::Error>> {
    loop {
        let line = host.next_raw_line()?;
        if line.contains("\"request_totals\"") {
            return Ok(line);
        }
    }
}

/// The host's next reload line, which must hold `count` keyed tenants.
#[cfg(windows)]
fn reloaded(host: &mut super::serve_cli::Serving, count: usize) -> TestResult {
    let line = host.next_line()?;
    let wanted = format!("\"keyed_tenants\":{count}");
    assert!(
        line.contains("\"reloaded\":true") && line.contains(&wanted),
        "{wanted}: {line}"
    );
    Ok(())
}

/// A key is made, rotated and revoked beside a running host. Each is live once its one line is out,
/// with nothing sent to the host. Then many are made in a row: the last line counts them all, and
/// there are no more lines than commands.
#[cfg(windows)]
#[test]
fn a_running_host_takes_up_every_key_command_by_itself() -> TestResult {
    let state = fresh_state_dir()?;
    let mut host = start_on(&state)?;
    let addr = host.addr();
    let first = issue_key(&state, "acme")?;
    reloaded(&mut host, 1)?;
    assert_eq!(get(addr, ACME_PROBE, Some(&first))?.0, 200, "a new key");
    let second = issue_key(&state, "acme")?;
    reloaded(&mut host, 1)?;
    assert_eq!(get(addr, ACME_PROBE, Some(&first))?.0, 401, "a rotated key");
    assert_eq!(
        get(addr, ACME_PROBE, Some(&second))?.0,
        200,
        "its successor"
    );
    let revoked = super::revoke(&state, "acme")?;
    let said = String::from_utf8(revoked.stdout)?;
    assert!(said.contains("a running serve by itself"), "{said}");
    reloaded(&mut host, 0)?;
    assert_eq!(
        get(addr, ACME_PROBE, Some(&second))?.0,
        401,
        "a revoked key"
    );
    let many = 24;
    for number in 0..many {
        issue_key(&state, &format!("t{number}"))?;
    }
    let all = format!("\"keyed_tenants\":{many}");
    let mut lines = 1;
    while !host.next_line()?.contains(&all) {
        lines += 1;
    }
    assert!(lines <= many, "{lines} lines for {many} commands");
    assert!(host.signal_and_wait("TERM")?.0.success());
    Ok(())
}
