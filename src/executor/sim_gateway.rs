//! The two doubles every terminal session simulation shares (larry#586,
//! larry#566): the one loopback OpenAI-compatible gateway (completions, HTTP
//! refusals and dropped connections, served in order, every request body kept so
//! a test reads exactly what the model was sent) and the scripted person who
//! approves, declines or cancels. `larry acp`'s sims drive the same gateway with
//! a remote door's [`remote_settings`] (larry#507).

use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
#[cfg(unix)]
use std::time::Duration;

use lgwks_std::json::{self, Value, json};

use super::session::{Approval, Observer};
#[cfg(unix)]
use super::{ExecError, Ledger, Settings};

/// What every simulation over this gateway returns.
pub(crate) type TestResult<Outcome = ()> =
    Result<Outcome, Box<dyn std::error::Error + Send + Sync>>;

/// A remote door's settings over a fresh `state` and the gateway at `url`:
/// the tenant's stored policy is `policy` and `work` is its one allowed root,
/// as `larry serve provision` leaves them.
#[cfg(unix)]
pub(crate) fn remote_settings(
    state: &str,
    url: &str,
    policy: &str,
    work: &Path,
) -> Result<Settings, ExecError> {
    let key = crate::executor::sim_tree::key_file(Path::new(state))
        .map_err(ExecError::StateDir)?
        .display()
        .to_string();
    let environment: Vec<(String, String)> = [
        ("LARRY_STATE_DIR", state),
        ("PATH", "/usr/bin:/bin"),
        ("LARRY_MODEL_KEY", "sim-turn"),
        ("LARRY_MODEL_URL", url),
        ("LARRY_MODEL", "sim-turn"),
        ("LARRY_POLICY", policy),
        ("LARRY_JOURNAL_KEY_FILE", &key),
    ]
    .iter()
    .map(|&(name, value)| (name.to_owned(), value.to_owned()))
    .collect();
    let read = move |name: &str| {
        environment
            .iter()
            .find(|entry| entry.0.as_str() == name)
            .map(|entry| entry.1.clone())
    };
    let local = Settings::from_env(read.clone())?;
    let ledger = Ledger::open(&local.state_dir)?;
    ledger.set_tenant_policy(local.tenant_text(), &local.policy)?;
    ledger.set_tenant_repo_root(local.tenant_text(), work)?;
    Settings::remote_from_env(read)
}

/// One scripted answer of the gateway.
#[derive(Debug, Clone)]
pub(crate) enum Reply {
    /// A finished completion whose content is the text.
    Said(String),
    /// A 200 whose body is exactly this document: a reply in any shape, such as
    /// one that calls tools.
    #[cfg(unix)]
    Document(String),
    /// A finished completion that also reports what it spent.
    #[cfg(unix)]
    Spent {
        /// The completion's content.
        content: String,
        /// Prompt tokens.
        prompt: u64,
        /// Completion tokens.
        completion: u64,
    },
    /// The gateway refuses with this status and body.
    Refused {
        /// The HTTP status.
        status: u16,
        /// The response body.
        body: String,
    },
    /// The gateway reads the request and hangs up without a byte.
    #[cfg(unix)]
    Dropped,
    /// A 200 `text/event-stream` whose body is these server-sent event blocks, in order
    /// (larry#508). With a `hold`, the gateway sends the first block and waits for the
    /// person to hear it before it sends the rest.
    #[cfg(unix)]
    Events {
        /// Each block whole, its blank line included.
        events: Vec<String>,
        /// What the rest waits on.
        hold: Option<Arc<Hold>>,
    },
}

/// How long a held stream waits for its first block to be heard before it sends the rest
/// anyway: a fail-safe that turns a client that never streams into a failed assertion,
/// never a hang. A stream heard in time is released at once, so no pass waits on it.
#[cfg(unix)]
const HOLD_BOUND: Duration = Duration::from_secs(10);

/// The rest of a held stream waits here until the person heard its first block.
#[derive(Debug, Default)]
pub(crate) struct Hold {
    /// Set once the person heard the first block.
    heard: Mutex<bool>,
    /// Woken when it is set.
    woke: Condvar,
    /// Whether the gateway was released by that hearing rather than by [`HOLD_BOUND`].
    #[cfg(unix)]
    released: AtomicBool,
}

impl Hold {
    /// The person heard the stream's first block.
    pub(crate) fn heard(&self) {
        if let Ok(mut heard) = self.heard.lock() {
            *heard = true;
            self.woke.notify_all();
        }
    }

    /// Whether the rest of the stream was sent only after its first block was heard.
    #[cfg(unix)]
    pub(crate) fn first_was_heard(&self) -> bool {
        self.released.load(Ordering::SeqCst)
    }

    /// Waits until the first block is heard, at most [`HOLD_BOUND`].
    #[cfg(unix)]
    fn wait(&self) {
        let Ok(heard) = self.heard.lock() else {
            return;
        };
        if let Ok((heard, _)) = self
            .woke
            .wait_timeout_while(heard, HOLD_BOUND, |heard| !*heard)
        {
            self.released.store(*heard, Ordering::SeqCst);
        }
    }
}

impl From<&str> for Reply {
    fn from(content: &str) -> Self {
        Self::Said(content.to_owned())
    }
}

impl From<String> for Reply {
    fn from(content: String) -> Self {
        Self::Said(content)
    }
}

/// A loopback gateway: the test binds it, serves the scripted replies on a
/// scoped thread, and drops it once the run returned. The server thread always
/// exits: after the run the test sets `done` and opens one more connection,
/// which wakes the one accept the server holds, so no thread outlives the test.
pub(crate) struct StubGateway {
    /// Where the client posts its completions.
    url: String,
    /// Set once the run returned, so the server stops after its wake-up.
    done: AtomicBool,
    /// The listener, dropped with the gateway.
    listener: TcpListener,
}

impl StubGateway {
    /// Binds a loopback socket for the scripted replies.
    pub(crate) fn bind() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        Ok(Self {
            url,
            done: AtomicBool::new(false),
            listener,
        })
    }

    /// Where this gateway listens.
    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// Serves `replies` in order on a scoped thread while `run` drives the code
    /// under test, and returns what it made with the body of every request that
    /// was answered. A request past the script is refused with a 400, so a run
    /// that asks too often fails at once instead of waiting out a timeout.
    pub(crate) fn serve_while<R>(
        &self,
        replies: Vec<Reply>,
        run: impl FnOnce() -> TestResult<R>,
    ) -> TestResult<(R, Vec<Value>)> {
        self.serve_while_seeing(replies, |_| (), run)
    }

    /// [`Self::serve_while`], calling `seeing` with a request's place once it is read and before
    /// it is answered, so a test looks at the run while it waits for that reply (larry#769).
    pub(crate) fn serve_while_seeing<R>(
        &self,
        replies: Vec<Reply>,
        seeing: impl Fn(usize) + Sync,
        run: impl FnOnce() -> TestResult<R>,
    ) -> TestResult<(R, Vec<Value>)> {
        let seeing = &seeing;
        std::thread::scope(|owner| {
            let server = owner.spawn(|| {
                let exhausted = std::iter::repeat_with(|| Reply::Refused {
                    status: 400,
                    body: String::from("{\"error\":{\"message\":\"script exhausted\"}}"),
                });
                let mut seen = Vec::new();
                for reply in replies.into_iter().chain(exhausted) {
                    let Ok((stream, _)) = self.listener.accept() else {
                        break;
                    };
                    if self.done.load(Ordering::SeqCst) {
                        break;
                    }
                    let at = seen.len();
                    let Ok(request) = respond(&stream, &reply, || seeing(at)) else {
                        break;
                    };
                    seen.push(request);
                }
                seen
            });
            let unwinding = Unwinding(self);
            let outcome = run();
            drop(unwinding);
            self.done.store(true, Ordering::SeqCst);
            wake(self.listener.local_addr()?, |_| Ok(()))?;
            match server.join() {
                Ok(seen) => Ok((outcome?, seen)),
                Err(panic) => Err(format!("the gateway thread panicked: {panic:?}").into()),
            }
        })
    }
}

/// Gateways whose server could not be woken while their run unwound.
static UNWOKEN: AtomicU64 = AtomicU64::new(0);

/// Stops the server when the run unwinds, so the scope ends with that panic instead of
/// waiting on an accept nobody will make (larry#294).
struct Unwinding<'gateway>(&'gateway StubGateway);

impl Drop for Unwinding<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        self.0.done.store(true, Ordering::SeqCst);
        let woken = self
            .0
            .listener
            .local_addr()
            .and_then(|address| wake(address, |_| Ok(())));
        if let Err(cause) = woken {
            // The test is already failing; this says why it may not end.
            let mut errors = io::stderr().lock();
            let said = writeln!(errors, "the sim gateway was not woken: {cause}");
            let lost = u64::from(said.is_err()).saturating_add(1);
            UNWOKEN.fetch_add(lost, Ordering::Relaxed);
        }
    }
}

/// A run that unwinds still stops the gateway, so the test ends on its panic. Without the
/// stop the scope waits on its server for ever, and a failed assertion reads as a hang
/// (larry#487 found it: a broken key file hung a session sim past every bound).
#[test]
#[should_panic(expected = "the run unwound")]
fn sim_a_run_that_unwinds_still_stops_the_gateway() {
    let Ok(gateway) = StubGateway::bind() else {
        return;
    };
    let served = gateway.serve_while(Vec::new(), || -> TestResult {
        assert!(gateway.url().is_empty(), "the run unwound");
        Ok(())
    });
    assert!(served.is_err(), "a run that unwound returns nothing");
}

/// Wakes the one accept the server holds with a connection to `address`.
/// `connected` is what a test does while that connection is open. Dropping the
/// connection closes it: an explicit shutdown is refused once the server has hung
/// up first, which says nothing about the run under test (larry#659).
fn wake(
    address: SocketAddr,
    connected: impl FnOnce(&TcpStream) -> io::Result<()>,
) -> io::Result<()> {
    let waking = TcpStream::connect(address)?;
    connected(&waking)
}

/// The server can accept the wake-up and close its end before the test thread
/// runs again, and a run that passed still passes. The end of stream read here is
/// that close having arrived, so the order is forced, never raced. Source: POSIX
/// `shutdown(2)`, which Darwin answers `ENOTCONN` on such a socket (larry#659).
#[test]
fn sim_the_gateway_wake_survives_a_server_that_hung_up_first() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut read = None;
    wake(listener.local_addr()?, |mut waking| {
        drop(listener.accept()?);
        read = Some(waking.read(&mut [0_u8; 1])?);
        Ok(())
    })?;
    assert_eq!(read, Some(0), "the server's close had not arrived");
    Ok(())
}

/// Reads one HTTP request off `stream`, calls `read`, answers it as `reply` says and
/// returns the request's JSON body.
fn respond(stream: &TcpStream, reply: &Reply, read: impl FnOnce()) -> io::Result<Value> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut content_length = 0_usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
            && let Ok(length) = value.trim().parse::<usize>()
        {
            content_length = length;
        }
    }
    let mut body = vec![0_u8; content_length];
    reader.read_exact(&mut body)?;
    drop(reader);
    let request = json::from_slice::<Value>(&body)
        .map_err(|cause| io::Error::new(io::ErrorKind::InvalidData, cause.to_string()))?;
    read();
    let (status, document) = match *reply {
        Reply::Said(ref content) => (
            200,
            json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}]})
                .to_string(),
        ),
        #[cfg(unix)]
        Reply::Spent {
            ref content,
            prompt,
            completion,
        } => (
            200,
            json!({
                "choices": [{"message": {"content": content}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": prompt, "completion_tokens": completion},
            })
            .to_string(),
        ),
        #[cfg(unix)]
        Reply::Document(ref document) => (200, document.clone()),
        Reply::Refused { status, ref body } => (status, body.clone()),
        #[cfg(unix)]
        Reply::Dropped => return Ok(request),
        #[cfg(unix)]
        Reply::Events {
            ref events,
            ref hold,
        } => {
            stream_events(stream, events, hold.as_deref())?;
            return Ok(request);
        }
    };
    let mut stream = stream.try_clone()?;
    write!(
        stream,
        "HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{document}",
        document.len(),
    )?;
    stream.flush()?;
    Ok(request)
}

/// Answers with `events` as a server-sent stream whose end is the closed connection, the
/// first block flushed alone and, under `hold`, the rest sent once it was heard.
#[cfg(unix)]
fn stream_events(stream: &TcpStream, events: &[String], hold: Option<&Hold>) -> io::Result<()> {
    let mut stream = stream.try_clone()?;
    write!(
        stream,
        "HTTP/1.1 200 Scripted\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
    )?;
    for (at, event) in events.iter().enumerate() {
        stream.write_all(event.as_bytes())?;
        stream.flush()?;
        if at == 0
            && let Some(hold) = hold
        {
            hold.wait();
        }
    }
    Ok(())
}

/// When a scripted person cancels the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::executor) enum Cancel {
    /// Never.
    Never,
    /// Once the session has asked more than this many times whether it is cancelled.
    #[cfg(unix)]
    AfterAsks(usize),
    /// While deciding on a step: the yes arrives with the cancel.
    OnApprove,
    /// While a command is starting, so the cancel lands mid-command.
    OnStart,
    /// On hearing the model's first draft, so the cancel lands mid-reply (larry#508).
    OnDraft,
}

/// The person's answers, scripted: each approval is spent in order, every
/// other observation is recorded for the assertions.
#[derive(Debug)]
pub(in crate::executor) struct Scripted {
    /// The approvals the run spends, in order.
    approvals: VecDeque<Approval>,
    /// Whether each finished step passed, in order.
    pub(in crate::executor) passed: Vec<bool>,
    /// What the model is shown for each finished step, in order.
    pub(in crate::executor) observations: Vec<String>,
    /// What the session said to the person, in order.
    pub(in crate::executor) messages: Vec<String>,
    /// Every step that started, as it was described.
    pub(in crate::executor) started: Vec<String>,
    /// The model's text as it was heard while it wrote, one entry a draft (larry#508).
    pub(in crate::executor) drafts: Vec<String>,
    /// The held stream the first draft releases.
    hold: Option<Arc<Hold>>,
    /// When this person cancels.
    cancel: Cancel,
    /// How often the session has asked whether the run is cancelled.
    asks: Cell<usize>,
    /// Set once the person has cancelled.
    cancelled: bool,
}

impl Scripted {
    /// Answers approvals from `approvals`, in order, and never cancels.
    pub(in crate::executor) fn new(approvals: Vec<Approval>) -> Self {
        Self::cancelling(approvals, Cancel::Never)
    }

    /// Answers approvals from `approvals` and cancels as `cancel` says.
    pub(in crate::executor) fn cancelling(approvals: Vec<Approval>, cancel: Cancel) -> Self {
        Self {
            approvals: approvals.into(),
            passed: Vec::new(),
            observations: Vec::new(),
            messages: Vec::new(),
            started: Vec::new(),
            drafts: Vec::new(),
            hold: None,
            cancel,
            asks: Cell::new(0),
            cancelled: false,
        }
    }

    /// This person, whose first heard draft releases `hold`.
    #[cfg(unix)]
    pub(in crate::executor) fn holding(mut self, hold: Arc<Hold>) -> Self {
        self.hold = Some(hold);
        self
    }
}

impl Observer for Scripted {
    fn approve(&mut self, _step: usize, _command: &str) -> Approval {
        if self.cancel == Cancel::OnApprove {
            self.cancelled = true;
        }
        match self.approvals.pop_front() {
            Some(approval) => approval,
            // An exhausted script declines: nothing runs, and the stop
            // exposes the script bug instead of running unscripted work.
            None => Approval::Decline,
        }
    }

    fn started(&mut self, _step: usize, command: &str) {
        self.started.push(command.to_owned());
        if self.cancel == Cancel::OnStart {
            self.cancelled = true;
        }
    }

    fn finished(&mut self, _step: usize, observation: &str, passed: bool) {
        self.observations.push(observation.to_owned());
        self.passed.push(passed);
    }

    fn message(&mut self, text: &str) {
        self.messages.push(text.to_owned());
    }

    fn drafted(&mut self, text: &str) {
        self.drafts.push(text.to_owned());
        if self.cancel == Cancel::OnDraft {
            self.cancelled = true;
        }
        if let Some(ref hold) = self.hold {
            hold.heard();
        }
    }

    fn cancelled(&self) -> bool {
        let asks = self.asks.get().saturating_add(1);
        self.asks.set(asks);
        #[cfg(unix)]
        if matches!(self.cancel, Cancel::AfterAsks(after) if asks > after) {
            return true;
        }
        self.cancelled
    }

    /// The poll of a call in flight runs as often as time passes, so it is no ask: a cancel
    /// counted in asks lands at the same step on every run.
    fn interrupts_call(&self) -> bool {
        self.cancelled
    }
}
