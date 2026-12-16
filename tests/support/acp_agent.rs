//! Drives one shipped `larry acp` process over its stdio transport for the Harbor journeys
//! (larry#93), split out of `acp_harbor_journey.rs` by responsibility (larry#341): this file
//! speaks the protocol, the journey file asserts what a user sees.
//!
//! Source: the Agent Client Protocol v1 (initialize, session/new, session/prompt,
//! session/update, stdio transport: one JSON-RPC message per line).

use std::collections::VecDeque;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use lgwks_std::json::{self, Value, json};

use crate::deadline::PATIENCE;
use crate::journal_key;
use crate::json_at::At;
use crate::larry_child;
use crate::larry_guard::Larry;

use crate::coverage::forward;

/// What every step here returns.
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// How the scripted client answers one `session/request_permission` (ACP v1).
#[derive(Debug, Clone)]
pub(crate) enum Answer {
    /// The `selected` outcome naming this option id.
    Select(&'static str),
    /// The `cancelled` outcome, as a client that cancelled the prompt turn sends it.
    Cancelled,
    /// A `session/cancel` notification and no answer to the request.
    CancelPrompt,
    /// These members instead of a well-formed `result`: a broken client.
    Broken(Value),
    /// No answer at all.
    Silent,
}

/// One `larry acp` process: its protocol pipes and its log.
pub(crate) struct Agent {
    /// The process, killed and reaped when the agent drops.
    child: Larry,
    /// The state ledger the ACP process reads.
    state: PathBuf,
    /// The policy to persist before opening each work root; empty means deny-all.
    policy: OsString,
    /// The protocol stream in; `None` once closed.
    stdin: Option<ChildStdin>,
    /// The protocol stream out.
    out: Lines,
    /// The agent's log.
    log: Lines,
    /// The answers to the next permission requests; once spent, the client
    /// selects the first allow option, as Harbor's ACP runner does.
    pub(crate) answers: VecDeque<Answer>,
    /// Every permission request the agent sent, in order.
    pub(crate) asked: Vec<Value>,
    /// The text of every `agent_thought_chunk`, in order: what the model wrote as it streamed
    /// (larry#508), kept apart so a journey's step sequence reads as it did.
    pub(crate) drafts: Vec<String>,
}

impl Agent {
    /// Starts `larry acp` with only PATH and `env` set. The child names the
    /// journal key file beside its state directory (larry#913).
    pub(crate) fn start(env: &[(&str, &OsStr)]) -> TestResult<Self> {
        let mut named: Vec<(&str, OsString)> = env
            .iter()
            .map(|&(name, value)| (name, value.to_os_string()))
            .collect();
        if let Some((name, file)) = journal_key::keyed_env(env)? {
            named.push((name, file.into_os_string()));
        }
        let borrowed: Vec<(&str, &OsStr)> = named
            .iter()
            .map(|&(name, ref value)| (name, value.as_os_str()))
            .collect();
        let state = named
            .iter()
            .find_map(|&(name, ref value)| {
                (name == "LARRY_STATE_DIR").then(|| PathBuf::from(value))
            })
            .ok_or("ACP test agent needs LARRY_STATE_DIR")?;
        let policy = match named
            .iter()
            .find_map(|&(name, ref value)| (name == "LARRY_POLICY").then(|| value.clone()))
        {
            Some(policy) => policy,
            None => OsString::from(""),
        };
        let (mut child, stdin, out) = larry_child::start("acp", &borrowed, Stdio::piped())?;
        let log = child.stderr.take().ok_or("stderr was not piped")?;
        Ok(Self {
            child,
            state,
            policy,
            stdin: Some(stdin),
            out: Lines::read(out, "protocol line")?,
            log: Lines::read(log, "log line")?,
            answers: VecDeque::new(),
            asked: Vec::new(),
            drafts: Vec::new(),
        })
    }

    /// Writes one message as its line.
    pub(crate) fn send(&mut self, message: &Value) -> TestResult {
        let stdin = self.stdin.as_mut().ok_or("stdin is closed")?;
        let mut line = message.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes())?;
        stdin.flush()?;
        Ok(())
    }

    /// Reads one message; end of output is an error. A permission request is
    /// answered from [`Self::answers`], kept in [`Self::asked`] and read past; a draft is
    /// kept in [`Self::drafts`] and read past.
    pub(crate) fn recv(&mut self) -> TestResult<Value> {
        loop {
            let line = self.out.next()?;
            if line.is_empty() {
                return Err("larry acp closed its output".into());
            }
            let message: Value = json::from_str(&line)?;
            let update = message
                .member("/params/update/sessionUpdate")
                .and_then(Value::as_str);
            if update == Some("agent_thought_chunk") {
                let text = message.at("/params/update/content/text")?.as_str();
                self.drafts
                    .push(text.ok_or("a draft carries text")?.to_owned());
                continue;
            }
            if message.get("method").and_then(Value::as_str) != Some("session/request_permission") {
                return Ok(message);
            }
            self.answer(message)?;
        }
    }

    /// Answers one permission request as the script says and records it.
    fn answer(&mut self, request: Value) -> TestResult {
        let id = request.at("/id")?.clone();
        let answer = match self.answers.pop_front() {
            Some(answer) => answer,
            None => Answer::Select(first_allow(&request)?),
        };
        let reply = |result: Value| json!({"jsonrpc":"2.0","id":id,"result":result});
        match answer {
            Answer::Select(option) => self.send(&reply(
                json!({"outcome":{"outcome":"selected","optionId":option}}),
            ))?,
            Answer::Cancelled => self.send(&reply(json!({"outcome":{"outcome":"cancelled"}})))?,
            Answer::CancelPrompt => {
                let session = request.at("/params/sessionId")?.as_str();
                self.send(&cancel(session.ok_or("the request names its session")?))?;
            }
            Answer::Broken(members) => {
                let mut frame = json!({"jsonrpc":"2.0","id":id});
                let into = frame.as_object_mut().ok_or("a frame is an object")?;
                for (name, value) in members.as_object().ok_or("members are an object")? {
                    into.insert(name.to_owned(), value.clone());
                }
                self.send(&frame)?;
            }
            Answer::Silent => {}
        }
        self.asked.push(request);
        Ok(())
    }

    /// Reads until the response to `id`, returning the notifications before it. A message with
    /// neither a method nor an id is no JSON-RPC 2.0 message (section 5): it fails the read at
    /// once rather than leaving it waiting on a reply that will never come (larry#960).
    pub(crate) fn until(&mut self, id: &Value) -> TestResult<(Vec<Value>, Value)> {
        let mut notes = Vec::new();
        loop {
            let message = self.recv()?;
            if message.get("method").is_some() {
                notes.push(message);
            } else if message.get("id").is_none() {
                return Err(format!("awaiting {id}, larry acp wrote {message}").into());
            } else if message.get("id") == Some(id) {
                return Ok((notes, message));
            }
        }
    }

    /// Sends a request and reads to its response.
    pub(crate) fn call(&mut self, request: &Value) -> TestResult<(Vec<Value>, Value)> {
        self.send(request)?;
        self.until(request.at("/id")?)
    }

    /// Initializes and opens one session in `cwd`, returning its id.
    pub(crate) fn open(&mut self, cwd: &Path) -> TestResult<String> {
        let mut provision = Command::new(env!("CARGO_BIN_EXE_larry"));
        provision
            .args(["serve", "provision"])
            .arg(cwd)
            .env_clear()
            .env("PATH", std::env::var("PATH")?)
            .env("LARRY_STATE_DIR", &self.state)
            .env("LARRY_POLICY", &self.policy)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        forward(&mut provision);
        let provision = provision.output()?;
        if !provision.status.success() {
            return Err(format!(
                "serve provision refused {}: {}",
                cwd.display(),
                String::from_utf8_lossy(&provision.stderr)
            )
            .into());
        }
        let (_, init) = self.call(&json!({"jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"protocolVersion":1,"clientCapabilities":{"terminal":false}}}))?;
        assert_eq!(*init.at("/result/protocolVersion")?, 1, "version 1");
        let (_, new) = self.call(&json!({"jsonrpc":"2.0","id":1,"method":"session/new",
            "params":{"cwd":cwd.to_string_lossy(),"mcpServers":[]}}))?;
        let session = new
            .at("/result/sessionId")?
            .as_str()
            .ok_or("session/new answers a session id")?;
        Ok(session.to_owned())
    }

    /// Reads log lines until one holds `text`.
    pub(crate) fn logged(&mut self, text: &str) -> TestResult {
        loop {
            let line = self.log.next()?;
            if line.is_empty() {
                return Err(format!("the log ended before {text:?}").into());
            }
            if line.contains(text) {
                return Ok(());
            }
        }
    }

    /// Sends SIGKILL mid-session and reaps the process: the crash the next start recovers.
    pub(crate) fn kill_9(&mut self) -> TestResult {
        self.child.kill()?;
        self.child.wait()?;
        Ok(())
    }

    /// Closes stdin and returns the exit code.
    pub(crate) fn finish(mut self) -> TestResult<Option<i32>> {
        self.stdin = None;
        Ok(self.child.wait()?.code())
    }
}

/// One pipe of the agent, read on its own thread so every read fails inside [`PATIENCE`]: an
/// agent that answers nothing fails the journey naming what it awaited, instead of holding
/// it until the mutation lane's 300 s bound cancels the shard (larry#960, PR #968).
struct Lines {
    /// Each line as read, then one empty line at end of output.
    lines: Receiver<io::Result<String>>,
    /// The reader, joined once the pipe ends; it ends when the killed child's pipe closes.
    reader: Option<JoinHandle<()>>,
    /// What one line of this pipe is, for the timeout's error.
    what: &'static str,
}

impl Lines {
    /// Starts reading `pipe`; the channel holds 64 unread lines before the reader waits.
    fn read(pipe: impl Read + Send + 'static, what: &'static str) -> io::Result<Self> {
        let (send, lines) = sync_channel(64);
        let reader = thread::Builder::new()
            .name(format!("acp-{what}"))
            .spawn(move || {
                let mut pipe = BufReader::new(pipe);
                loop {
                    let mut line = String::new();
                    let read = pipe.read_line(&mut line);
                    let ended = !matches!(read, Ok(1..));
                    if send.send(read.map(|_| line)).is_err() || ended {
                        return;
                    }
                }
            })?;
        Ok(Self {
            lines,
            reader: Some(reader),
            what,
        })
    }

    /// The next line, empty at end of output.
    fn next(&self) -> TestResult<String> {
        match self.lines.recv_timeout(PATIENCE) {
            Ok(line) => Ok(line?),
            Err(RecvTimeoutError::Disconnected) => Ok(String::new()),
            Err(RecvTimeoutError::Timeout) => {
                Err(format!("larry acp wrote no {} inside {PATIENCE:?}", self.what).into())
            }
        }
    }
}

impl Drop for Lines {
    /// Drains to the reader's end inside [`PATIENCE`], then joins it. The child is killed
    /// before its pipes drop (`Agent::child` is its first field), so the pipe ends and the
    /// reader with it; a drop never waits on the pipe past that bound.
    fn drop(&mut self) {
        let start = Instant::now();
        while let Some(left) = PATIENCE.checked_sub(start.elapsed()) {
            if let Err(RecvTimeoutError::Disconnected) = self.lines.recv_timeout(left) {
                break;
            }
        }
        if let Some(reader) = self.reader.take().filter(JoinHandle::is_finished) {
            let joined = reader.join();
            assert!(
                joined.is_ok() || thread::panicking(),
                "the acp {} reader panicked: {joined:?}",
                self.what
            );
        }
    }
}

/// The id of the first option whose kind allows, in list order: what Harbor's
/// ACP runner selects (`acp_runner.py`, `request_permission`).
fn first_allow(request: &Value) -> TestResult<&'static str> {
    let options = request
        .at("/params/options")?
        .as_array()
        .ok_or("options are an array")?;
    let first = options
        .iter()
        .find(|option| {
            option
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.starts_with("allow_"))
        })
        .and_then(|option| option.get("optionId")?.as_str())
        .ok_or("an allow option")?;
    match first {
        "allow-once" => Ok("allow-once"),
        other => Err(format!("the first allow option is {other}, not allow-once").into()),
    }
}

/// A `session/prompt` request carrying `text`.
pub(crate) fn prompt(id: u64, session: &str, text: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"session/prompt",
        "params":{"sessionId":session,"prompt":[{"type":"text","text":text}]}})
}

/// A `session/cancel` notification for `session`.
pub(crate) fn cancel(session: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}})
}

/// The `sessionUpdate` kinds of `notes`, in order.
pub(crate) fn kinds(notes: &[Value]) -> Vec<String> {
    notes
        .iter()
        .filter_map(|note| note.member("/params/update/sessionUpdate")?.as_str())
        .map(str::to_owned)
        .collect()
}

/// The text of the `agent_message_chunk` among `notes`.
pub(crate) fn said(notes: &[Value]) -> Option<&str> {
    notes
        .iter()
        .find(|note| {
            note.member("/params/update/sessionUpdate")
                .and_then(Value::as_str)
                == Some("agent_message_chunk")
        })
        .and_then(|note| note.member("/params/update/content/text")?.as_str())
}

/// The text of message `index` of the model request `body`.
pub(crate) fn message_text(body: &[u8], index: usize) -> TestResult<String> {
    let request = json::from_slice::<Value>(body)?;
    let text = request
        .at(&format!("/messages/{index}/content"))?
        .as_str()
        .ok_or("the request carries that message")?;
    Ok(text.to_owned())
}
