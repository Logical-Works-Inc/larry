//! The shipped `larry serve` as a child process, its `serve key` issuer, its
//! `serve revoke` runner, a bulk key-store filler, and one HTTP/1.1 exchange
//! against it. Shared by `tests/serve_journey.rs` and `tests/sim_serve.rs`
//! (larry#88, larry#89, larry#210), so the host is started, keyed, revoked, read
//! and stopped one way. Its standard output is read by one thread with a
//! deadline, so a host that never prints a line fails the test instead of
//! hanging it (larry#269).

use std::error::Error;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{ChildStderr, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Duration;

use lgwks_deps::storefront::rusqlite;
use lgwks_std::json::{self, Value};

use crate::coverage::forward;
use crate::host_stop::send_signal;
#[cfg(windows)]
use crate::host_stop::{self, Event};
use crate::journal_key;
use crate::larry_guard::Larry;
use crate::system_env;
// Each test binary that includes this file declares `temp_dir` at its root, so the guard
// is loaded once however many support files share it.
pub(crate) use crate::temp_dir::TempDir;

/// How long one exchange may take before the host is called broken: a bound on
/// a hung host, never the pace of a working one. A serving line and every later
/// line share it.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(20);

/// Lines the reader may hold before it waits for the test. A host that printed more
/// event lines than the test has read waits in the pipe, as it would behind a slow
/// log collector (larry#727).
const LINE_BACKLOG: usize = 64;

/// How the standard library names exit code 1 of a child.
pub(crate) const EXIT_ONE: &str = if cfg!(windows) {
    "exit code: 1"
} else {
    "exit status: 1"
};

/// A fresh, empty state directory under the system temp dir, removed when its
/// guard drops (larry#267).
pub(crate) fn fresh_state_dir() -> std::io::Result<TempDir> {
    TempDir::new()
}

/// `larry serve <verb> <tenant>` against `state`, cleared except PATH and the
/// coverage profile: the one builder `issue_key` and `revoke` share, so the two
/// verbs never drift apart. The child names the journal key file beside `state`
/// (larry#913).
fn serve_command(verb: &str, tenant: &str, state: &Path) -> Result<Command, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .args(["serve", verb, tenant])
        .env_clear()
        .env("LARRY_STATE_DIR", state)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null());
    journal_key::keyed_command(&mut command, &[("LARRY_STATE_DIR", state.as_os_str())])?;
    forward(&mut command);
    Ok(command)
}

/// `larry serve key <tenant>` against `state`: the key it printed once.
pub(crate) fn issue_key(state: &Path, tenant: &str) -> Result<String, Box<dyn Error>> {
    let output = serve_command("key", tenant, state)?.output()?;
    if !output.status.success() {
        return Err(format!(
            "serve key {tenant:?}: {}, {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let printed: Value = json::from_slice(&output.stdout)?;
    Ok(String::from(
        printed
            .get("key")
            .and_then(Value::as_str)
            .ok_or("serve key prints its key")?,
    ))
}

/// `larry serve revoke <tenant>` against `state`: the child's whole output, so
/// a test reads its status and its refusal text.
pub(crate) fn revoke(state: &Path, tenant: &str) -> Result<Output, Box<dyn Error>> {
    Ok(serve_command("revoke", tenant, state)?.output()?)
}

/// Opens `state`'s store to change it by hand. On Windows the log stays when this closes: the host
/// may be opening the store, and `SQLite` would then make a new log with no owner named, which larry
/// refuses in an elevated shell (ADR 0274).
fn by_hand(state: &Path) -> Result<rusqlite::Connection, Box<dyn Error>> {
    let conn = rusqlite::Connection::open(state.join("executor.db"))?;
    conn.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        cfg!(windows),
    )?;
    Ok(conn)
}

/// Inserts `count` tenant key rows straight into the store `issue_key` created in
/// `state`, named `tenant-<from>` onward, each with a 64 hex digest. One
/// transaction, so filling the cap stays fast.
pub(crate) fn fill_key_store(
    state: &Path,
    from: usize,
    count: usize,
) -> Result<(), Box<dyn Error>> {
    let mut conn = by_hand(state)?;
    let transaction = conn.transaction()?;
    for offset in 0..count {
        let index = from.saturating_add(offset);
        transaction.execute(
            "INSERT INTO tenant_keys (tenant, digest) VALUES (?1, ?2)",
            rusqlite::params![format!("tenant-{index}"), format!("{index:064x}")],
        )?;
    }
    transaction.commit()?;
    Ok(())
}

/// Leaves in `state`'s store what a key command does that changes no key: a new state of the keys.
/// Windows has no SIGHUP, so there this is how a test has a host read its store once more, one
/// changed by hand included.
#[cfg(windows)]
fn touch_keys(state: &Path) -> Result<(), Box<dyn Error>> {
    let mut conn = by_hand(state)?;
    let transaction = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let last: i64 = transaction.query_row(
        "SELECT token FROM key_epochs ORDER BY id DESC LIMIT 1",
        [],
        |row| row.get(0),
    )?;
    let token = if last == 1 { 2 } else { 1 };
    transaction.pragma_update(None, "application_id", token)?;
    transaction.execute("INSERT INTO key_epochs(token) VALUES (?1)", [token])?;
    transaction.commit()?;
    Ok(())
}

/// Has the host `pid` read the store in `state` once more, whether or not a key changed: SIGHUP, and
/// on Windows a new state of the same keys.
pub(crate) fn read_again(pid: u32, state: &Path) -> Result<(), Box<dyn Error>> {
    if !state.is_dir() {
        return Err(format!("host {pid} has no state directory at {}", state.display()).into());
    }
    #[cfg(windows)]
    let asked = touch_keys(state);
    #[cfg(unix)]
    let asked = send_signal(pid, "HUP");
    asked
}

/// A running `larry serve` and the address it printed. Dropping it kills the
/// child, so a failed test leaves no host behind.
pub(crate) struct Serving {
    /// The child; `None` once it was waited for.
    child: Option<Larry>,
    /// The child's process id, for sending it a signal and reading its memory.
    pub(crate) pid: u32,
    /// The child's standard output, read one line at a time by `reader`.
    lines: Option<Receiver<io::Result<String>>>,
    /// The reader thread, joined with the host.
    reader: Option<Reader>,
    /// The address from the serving line.
    addr: SocketAddr,
}

/// Reads `stdout` one line at a time on a thread the [`Serving`] owns, so the
/// test waits on the channel with a deadline instead of blocking in
/// `read_line` (larry#269). Killing the child closes the pipe and ends the
/// thread; an empty line means the output ended, and a read error is its only
/// error.
fn forward_lines(
    mut stdout: BufReader<ChildStdout>,
) -> io::Result<(Receiver<io::Result<String>>, Reader)> {
    let (sender, lines): (SyncSender<io::Result<String>>, _) = mpsc::sync_channel(LINE_BACKLOG);
    // The thread ends on the end of output, a read error or a closed channel, and hands back
    // the one message the closed channel no longer took, so no send result is lost.
    let reader = std::thread::Builder::new()
        .name(String::from("serve-lines"))
        .spawn(move || {
            loop {
                let mut line = String::new();
                let read = stdout.read_line(&mut line);
                let last = !matches!(read, Ok(count) if count > 0);
                if let Err(unsent) = sender.send(read.map(|_count| line)) {
                    return Some(unsent.0);
                }
                if last {
                    return None;
                }
            }
        })?;
    Ok((lines, reader))
}

/// The reader thread of [`forward_lines`]: it returns the message it could not deliver.
type Reader = JoinHandle<Option<io::Result<String>>>;

/// Kills and reaps `child`, closes `lines` and joins `reader`, in that order. A line the closed
/// channel no longer took is expected after the kill; a read error or a panic is not.
fn shut_down(
    child: Option<Larry>,
    lines: Option<Receiver<io::Result<String>>>,
    reader: Option<Reader>,
) -> Result<(), Box<dyn Error>> {
    if let Some(mut child) = child {
        child.kill()?;
        child.wait()?;
    }
    {
        // Closing the receiver before the join returns a reader parked on a full channel.
        let _closed = lines;
    }
    match reader.map(JoinHandle::join) {
        None | Some(Ok(None | Some(Ok(_)))) => Ok(()),
        Some(Ok(Some(Err(cause)))) => {
            Err(format!("the host's stdout failed after the test stopped: {cause}").into())
        }
        Some(Err(panic)) => Err(format!("the serve-lines reader panicked: {panic:?}").into()),
    }
}

/// The next line `lines` carries within `within`, or a typed failure naming the
/// bound: a host that never prints fails instead of hanging the test (larry#269).
fn await_line(
    lines: &Receiver<io::Result<String>>,
    within: Duration,
) -> Result<String, Box<dyn Error>> {
    match lines.recv_timeout(within) {
        Ok(Ok(line)) => Ok(line),
        Ok(Err(cause)) => Err(format!("the host's stdout could not be read: {cause}").into()),
        Err(RecvTimeoutError::Timeout) => {
            Err(format!("the host printed no line within {within:?}").into())
        }
        Err(RecvTimeoutError::Disconnected) => {
            Err("the host's stdout closed without a line".into())
        }
    }
}

/// The child's stderr, read whole after it exited.
fn stderr_text(stderr: Option<ChildStderr>) -> String {
    let mut text = String::new();
    if let Some(mut stream) = stderr {
        match stream.read_to_string(&mut text) {
            Ok(_) => {}
            // The child closed its stderr before the read ended: the text says so, and the exit
            // status stays the evidence.
            Err(cause) => {
                text.push_str("<stderr unreadable: ");
                text.push_str(&cause.to_string());
                text.push('>');
            }
        }
    }
    text
}

impl Serving {
    /// Start `larry serve` with only PATH, `env` and what the system needs set, from the system temp
    /// directory, and read its serving line within [`EXCHANGE_TIMEOUT`]: a host
    /// that never prints fails typed instead of hanging the test (larry#269).
    pub(crate) fn start(env: &[(&str, &str)]) -> Result<Self, Box<dyn Error>> {
        #[cfg(windows)]
        let command = {
            let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
            host_stop::stoppable(&mut command, false);
            command
        };
        #[cfg(unix)]
        let command = Command::new(env!("CARGO_BIN_EXE_larry"));
        Self::start_as(command, env)
    }

    /// [`Serving::start`] in a console of the host's own, which [`Serving::close_console`] closes.
    #[cfg(windows)]
    pub(crate) fn start_in_a_console(env: &[(&str, &str)]) -> Result<Self, Box<dyn Error>> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
        host_stop::stoppable(&mut command, true);
        Self::start_as(command, env)
    }

    /// Starts `command`, the binary with nothing said yet, as [`Serving::start`] has it.
    fn start_as(mut command: Command, env: &[(&str, &str)]) -> Result<Self, Box<dyn Error>> {
        command
            .arg("serve")
            .env_clear()
            .env("PATH", std::env::var("PATH")?)
            .envs(env.iter().copied());
        system_env::keep(&mut command);
        journal_key::keyed_command(&mut command, env)?;
        command
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        forward(&mut command);
        let mut child = Larry::spawn(&mut command)?;
        let stdout = child
            .stdout
            .take()
            .ok_or("the child's stdout was not piped")?;
        let (lines, reader) = forward_lines(BufReader::new(stdout))?;
        let line = match await_line(&lines, EXCHANGE_TIMEOUT) {
            Ok(line) => line,
            Err(cause) => {
                // The host never printed: kill and reap it, then return the refusal, with the
                // stop's own failure when there is one.
                return Err(match shut_down(Some(child), Some(lines), Some(reader)) {
                    Ok(()) => cause,
                    Err(stop) => format!("{cause}; the host would not stop: {stop}").into(),
                });
            }
        };
        if line.is_empty() {
            let status = child.wait()?;
            let stderr = stderr_text(child.stderr.take());
            let stopped = shut_down(None, Some(lines), Some(reader));
            return Err(format!(
                "larry serve printed no serving line: {status}, {stderr}; reader: {stopped:?}"
            )
            .into());
        }
        let printed: Value = json::from_str(&line)?;
        let serving = printed
            .get("serving")
            .and_then(Value::as_str)
            .ok_or("the serving line names its address")?;
        // A host given a certificate says `https`, and one given none says `http`.
        let scheme = if env.iter().any(|pair| pair.0 == "LARRY_SERVE_TLS_CERT") {
            "https://"
        } else {
            "http://"
        };
        let addr = serving
            .strip_prefix(scheme)
            .ok_or_else(|| format!("the serving address {serving} is not {scheme}"))?
            .parse()?;
        Ok(Self {
            pid: child.id(),
            child: Some(child),
            lines: Some(lines),
            reader: Some(reader),
            addr,
        })
    }

    /// The address the host is serving on.
    pub(crate) const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The next line the host prints that is not a request event, such as a reload's
    /// acknowledgement: a line with an `event` member is read past (larry#727). Each line
    /// has [`EXCHANGE_TIMEOUT`].
    pub(crate) fn next_line(&mut self) -> Result<String, Box<dyn Error>> {
        loop {
            let line = self.next_raw_line()?;
            let printed: Value = json::from_str(&line)?;
            if printed.get("event").is_none() {
                return Ok(line);
            }
        }
    }

    /// The next line the host prints on standard output, whatever it is, without its
    /// newline, within [`EXCHANGE_TIMEOUT`].
    pub(crate) fn next_raw_line(&mut self) -> Result<String, Box<dyn Error>> {
        let lines = self.lines.as_ref().ok_or("the host's output is closed")?;
        let line = await_line(lines, EXCHANGE_TIMEOUT)?;
        if line.is_empty() {
            return Err("the host printed no further line".into());
        }
        Ok(String::from(line.trim_end()))
    }

    /// Holds that the host prints nothing for `span`, and is there at its end.
    #[cfg(windows)]
    pub(crate) fn says_nothing_for(&self, span: Duration) -> Result<(), Box<dyn Error>> {
        let lines = self.lines.as_ref().ok_or("the host's output is closed")?;
        match lines.recv_timeout(span) {
            Err(RecvTimeoutError::Timeout) => Ok(()),
            said => Err(format!("the host was to say nothing: {said:?}").into()),
        }
    }

    /// The host's process id.
    pub(crate) const fn pid(&self) -> u32 {
        self.pid
    }

    /// Send `signal` (`TERM`, `HUP`, `KILL` and the like) without waiting.
    pub(crate) fn signal(&self, signal: &str) -> Result<(), Box<dyn Error>> {
        send_signal(self.pid(), signal)
    }

    /// Closes the window of the console the host was given.
    #[cfg(windows)]
    pub(crate) fn close_console(&self) -> Result<(), Box<dyn Error>> {
        host_stop::send(Event::Close, self.pid())
    }

    /// Has the host read the key command that was just run: SIGHUP, and nothing on Windows, where the
    /// host sees the command by itself (larry#1091).
    pub(crate) fn read_command(&self) -> Result<(), Box<dyn Error>> {
        if cfg!(windows) {
            return Ok(());
        }
        self.signal("HUP")
    }

    /// [`read_again`] for this host.
    pub(crate) fn read_again(&self, state: &Path) -> Result<(), Box<dyn Error>> {
        read_again(self.pid(), state)
    }

    /// Wait for the exit of a host that was told to stop; its status and stderr.
    pub(crate) fn wait(&mut self) -> Result<(ExitStatus, String), Box<dyn Error>> {
        let mut child = self.child.take().ok_or("the host was already waited for")?;
        let status = child.wait()?;
        Ok((status, stderr_text(child.stderr.take())))
    }

    /// Send `signal` (`TERM` or `KILL`) and wait for the exit; its status and stderr.
    pub(crate) fn signal_and_wait(
        &mut self,
        signal: &str,
    ) -> Result<(ExitStatus, String), Box<dyn Error>> {
        if cfg!(windows) && signal == "KILL" {
            let child = self.child.as_mut();
            child.ok_or("the host was already waited for")?.kill()?;
        } else {
            self.signal(signal)?;
        }
        self.wait()
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        // A child already gone still kills and reaps cleanly; a host that would not stop fails
        // the test that owned it, unless that test is already failing.
        let stopped = shut_down(self.child.take(), self.lines.take(), self.reader.take());
        assert!(
            std::thread::panicking() || stopped.is_ok(),
            "the serve host would not stop: {stopped:?}"
        );
    }
}

/// A host that never prints its serving line fails the start with a typed
/// message inside the bound, never a hang (larry#269): `sort` blocked on a pipe
/// that stays open is that host, with no wall-clock sleep anywhere.
#[test]
fn a_host_that_never_prints_its_line_fails_within_the_bound() -> Result<(), Box<dyn Error>> {
    let mut silent = Larry::spawn(
        Command::new("sort")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )?;
    let stdout = silent
        .stdout
        .take()
        .ok_or("the silent host's stdout was not piped")?;
    let (lines, reader) = forward_lines(BufReader::new(stdout))?;
    let bound = Duration::from_millis(150);
    let message = match await_line(&lines, bound) {
        Ok(line) => return Err(format!("the silent host printed {line:?}").into()),
        Err(cause) => cause.to_string(),
    };
    shut_down(Some(silent), Some(lines), Some(reader))?;
    assert!(
        message.contains("printed no line within"),
        "the failure names the bound: {message}"
    );
    Ok(())
}

/// Whether `cause` says that the other side closed before it had read everything.
fn is_closed(cause: &io::Error) -> bool {
    matches!(
        cause.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
    )
}

/// Sends `request` on `stream` and reads the answer to its end. A refused body (413) may close before it
/// is all written, and Windows then drops what it has not handed over: so there the answer is read
/// while the request is sent, and what came before such an end is the answer.
fn answer_to(stream: &TcpStream, request: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    let (mut sending, mut reading) = (stream, stream);
    let mut answer = Vec::new();
    let (sent, read) = if cfg!(windows) {
        std::thread::scope(|scope| {
            let sent = scope.spawn(move || sending.write_all(request));
            let read = reading.read_to_end(&mut answer);
            (sent.join(), read)
        })
    } else {
        let sent = sending.write_all(request);
        (Ok(sent), reading.read_to_end(&mut answer))
    };
    match sent.map_err(|panic| format!("the sender panicked: {panic:?}"))? {
        Ok(()) => {}
        Err(ref cause) if is_closed(cause) => {}
        Err(cause) => return Err(cause.into()),
    }
    match read {
        Ok(_) => {}
        Err(ref cause) if cfg!(windows) && is_closed(cause) && !answer.is_empty() => {}
        Err(cause) => return Err(cause.into()),
    }
    Ok(answer)
}

/// One request on a fresh connection, with `key` as its bearer token when
/// given: its status and body. The connection closes after the answer, so the
/// read ends with it.
pub(crate) fn exchange(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &[u8],
    key: Option<&str>,
) -> Result<(u16, String), Box<dyn Error>> {
    let auth = match key {
        Some(token) => format!("authorization: Bearer {token}\r\n"),
        None => String::new(),
    };
    // Every route takes a JSON body alone, and an undeclared one is a 415 (lgwks_runtime 0.3.0).
    let declared = if body.is_empty() {
        ""
    } else {
        "content-type: application/json\r\n"
    };
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nhost: {addr}\r\n{auth}{declared}content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    // In one write: an answer to the head alone would close on a body still on its way, and that reset
    // drops an answer Windows has not handed over.
    request.extend_from_slice(body);
    let stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(EXCHANGE_TIMEOUT))?;
    stream.set_write_timeout(Some(EXCHANGE_TIMEOUT))?;
    let answer = answer_to(&stream, &request)?;
    let text = String::from_utf8(answer)?;
    let (status_line, rest) = text.split_once("\r\n").ok_or("no status line")?;
    let status = status_line
        .strip_prefix("HTTP/1.1 ")
        .and_then(|line| line.get(..3))
        .ok_or("not an HTTP/1.1 status line")?
        .parse()?;
    let (_, answered) = rest.split_once("\r\n\r\n").ok_or("no end of head")?;
    Ok((status, String::from(answered)))
}

/// `GET path` with no body, as `key` when given.
pub(crate) fn get(
    addr: SocketAddr,
    path: &str,
    key: Option<&str>,
) -> Result<(u16, String), Box<dyn Error>> {
    exchange(addr, "GET", path, b"", key)
}

/// The probe body the shipped binary answers, built independently of it.
pub(crate) fn probe_body() -> String {
    String::from("{\"status\":\"ok\",\"service\":\"larry\"}")
}
