//! The container path of `larry acp` (larry#507), which a journey on a host
//! that proves no container cannot reach: the agent served over a socket pair,
//! its host proven by a fake root, its model a loopback gateway.
//!
//! Source: Docker's `/.dockerenv` marker and the Agent Client Protocol v1
//! `session/request_permission`. Requirement proved: Harbor's run in a task
//! container keeps working (a proven container runs an allowed command in the
//! session's own directory, with no second ask), it still asks first, it still
//! needs `model.command`, and a host that proves nothing is confined.

use std::collections::BTreeMap;
use std::io::{self, Write};
#[cfg(unix)]
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

use lgwks_std::json::json;
#[cfg(unix)]
use lgwks_std::json::{self, Value};

use super::permission::{DEFAULT_WAIT, Waiting, wait};
use super::sim::live;
use super::updates::{Updates, title};
use super::{Book, abandon_all, locked, mark, prove};
#[cfg(unix)]
use super::{Host, serve_bounded};
#[cfg(unix)]
use crate::executor::sim_gateway::{Reply, StubGateway, TestResult, remote_settings};
use crate::executor::sim_tree::scratch;
use crate::executor::{Approval, Isolation, Observer};
#[cfg(unix)]
use crate::executor::{ExecError, Settings};
use crate::faults::Faults;
#[cfg(unix)]
use crate::json_at::At;
#[cfg(unix)]
use crate::mcp::wire;
use crate::sim_error::SimError;

/// The policy a Harbor operator sets inside a task container.
#[cfg(unix)]
const FULL: &str = "file.read,file.write,process.spawn,model.invoke,model.command,net.egress";

/// How long the client waits for one frame: a failure deadline, never the pace. A mutant that
/// answers nothing fails the sim inside it instead of holding the mutation shard to its
/// 300 s bound (larry#960, PR #968).
#[cfg(unix)]
const HEARD_WITHIN: Duration = Duration::from_secs(30);

/// The same without leave for the model to choose commands on the host.
#[cfg(unix)]
const NO_COMMANDS: &str = "file.read,file.write,process.spawn,model.invoke,net.egress";

/// What one served session came to.
#[cfg(unix)]
struct Served {
    /// The permission requests the agent sent.
    asked: Vec<Value>,
    /// The prompt's reply.
    reply: Value,
    /// Whether the command's file is in the session's directory.
    made: bool,
}

/// Writes one frame to the agent.
#[cfg(unix)]
fn tell(to: &mut UnixStream, frame: &Value) -> io::Result<()> {
    to.write_all(&wire::encode(frame, &Faults::operator(None)))
}

/// Reads one frame from the agent.
#[cfg(unix)]
fn hear(from: &mut BufReader<UnixStream>) -> Result<Value, SimError> {
    let mut line = String::new();
    if from.read_line(&mut line)? == 0 {
        return Err(SimError::Missing("a frame: the agent closed its output"));
    }
    Ok(json::from_str(&line)?)
}

/// Opens a session in `work`, prompts it and answers every ask with `option`;
/// returns the asks and the prompt's reply.
#[cfg(unix)]
fn client(mut to: UnixStream, work: &Path, option: &str) -> Result<(Vec<Value>, Value), SimError> {
    let mut from = BufReader::new(to.try_clone()?);
    from.get_ref().set_read_timeout(Some(HEARD_WITHIN))?;
    tell(
        &mut to,
        &json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":1}}),
    )?;
    hear(&mut from)?;
    tell(
        &mut to,
        &json!({"jsonrpc":"2.0","id":1,"method":"session/new",
            "params":{"cwd":work.to_string_lossy(),"mcpServers":[]}}),
    )?;
    let opened = hear(&mut from)?;
    let session = opened
        .member("/result/sessionId")
        .ok_or(SimError::Missing("a session id"))?;
    tell(
        &mut to,
        &json!({"jsonrpc":"2.0","id":2,"method":"session/prompt",
            "params":{"sessionId":session,"prompt":[{"type":"text","text":"make it"}]}}),
    )?;
    let mut asked = Vec::new();
    loop {
        let message = hear(&mut from)?;
        if message.get("method").and_then(Value::as_str) == Some("session/request_permission") {
            let id = message.member("/id").ok_or(SimError::Missing("an id"))?;
            tell(
                &mut to,
                &json!({"jsonrpc":"2.0","id":id,
                    "result":{"outcome":{"outcome":"selected","optionId":option}}}),
            )?;
            asked.push(message);
        } else if message.member("/id") == Some(&json!(2)) {
            to.shutdown(std::net::Shutdown::Write)?;
            return Ok((asked, message));
        }
    }
}

/// The one command most sessions here run, and the last one of a longer script.
#[cfg(unix)]
const MAKE: &str = r#"{"command":"touch made.txt"}"#;

/// Serves one prompt whose model takes `steps` and then says done, on `host`,
/// under `policy`, the client answering `option`. The last step is [`MAKE`].
#[cfg(unix)]
fn served(host: Host, policy: &str, option: &str, steps: &[&str]) -> TestResult<Served> {
    let root = scratch("acp-permission")?;
    let (state, work) = (root.join("state"), root.join("work"));
    std::fs::create_dir_all(&work)?;
    let gateway = StubGateway::bind()?;
    let settings: Result<Settings, ExecError> = Ok(remote_settings(
        state
            .to_str()
            .ok_or(SimError::Missing("a UTF-8 state directory"))?,
        gateway.url(),
        policy,
        &work,
    )?);
    let replies = steps
        .iter()
        .chain([&r#"{"done":"made"}"#])
        .map(|&reply| Reply::from(reply))
        .collect();
    let ((asked, reply), _) = gateway.serve_while(replies, || -> TestResult<_> {
        let (near, far) = UnixStream::pair()?;
        let reader = BufReader::new(far.try_clone()?);
        std::thread::scope(|scope| {
            let agent = scope.spawn(|| {
                serve_bounded(
                    reader,
                    far,
                    wire::MAX_FRAME_BYTES,
                    &settings,
                    host,
                    io::sink(),
                )
            });
            let heard = client(near, &work, option);
            match agent.join() {
                Ok(ended) => ended?,
                Err(_panic) => return Err("the agent panicked".into()),
            }
            Ok(heard?)
        })
    })?;
    Ok(Served {
        asked,
        reply,
        made: work.join("made.txt").exists(),
    })
}

/// The host `prove` finds at `root`, and the line it logs.
fn proven(root: &Path) -> Result<(Isolation, String), SimError> {
    let mut log = Vec::new();
    let isolation = prove(root, &mut log)?;
    Ok((isolation, String::from_utf8(log)?))
}

/// A root with Docker's marker opens the host, an empty one does not, and one
/// whose marker cannot be read proves nothing and says so. On Windows the marker opens nothing:
/// it is Linux's, so there anybody may have made it (larry#962).
#[test]
fn sim_acp_permission_only_a_proven_container_opens_the_host() -> Result<(), SimError> {
    let docker = scratch("acp-proof-docker")?;
    std::fs::write(docker.join(".dockerenv"), "")?;
    let unproven = (
        Isolation::workspace(),
        "larry acp: no container is proven; an allowed command runs in a confined copy\n"
            .to_owned(),
    );
    let marked = if cfg!(windows) {
        unproven.clone()
    } else {
        (
            Isolation::Host,
            "larry acp: a container is proven by /.dockerenv; an allowed command runs on this host\n"
                .to_owned(),
        )
    };
    assert_eq!(proven(&docker)?, marked);
    assert_eq!(proven(&scratch("acp-proof-empty")?)?, unproven);
    let broken = scratch("acp-proof-broken")?;
    std::fs::write(broken.join("run"), "")?;
    let (isolation, line) = proven(&broken)?;
    assert_eq!(isolation, Isolation::workspace());
    // Below a file Unix refuses the look, and Windows finds nothing there.
    let said = if cfg!(windows) {
        "no container is proven"
    } else {
        "could not be read"
    };
    assert!(line.contains(said), "{line}");
    Ok(())
}

/// In a proven container an allowed command is asked once and runs in the
/// session's directory; a rejected one never runs; and without `model.command`
/// nothing is asked and nothing runs.
#[cfg(unix)]
#[test]
fn sim_acp_permission_in_a_container_asks_then_runs_on_the_host() -> TestResult {
    let docker = scratch("acp-container")?;
    std::fs::write(docker.join(".dockerenv"), "")?;
    let host = Host {
        isolation: proven(&docker)?.0,
        wait: DEFAULT_WAIT,
    };
    let allowed = served(host, FULL, "allow-once", &[MAKE])?;
    assert!(allowed.made, "it ran in the directory: {}", allowed.reply);
    assert_eq!(allowed.asked.len(), 1, "one ask, no apply ask");
    assert_eq!(
        allowed
            .reply
            .member("/result/_meta/larry/report/session/isolation/mode"),
        Some(&json!("host"))
    );
    let rejected = served(host, FULL, "reject", &[MAKE])?;
    assert!(
        !rejected.made,
        "a reject runs nothing in a container either"
    );
    assert_eq!(rejected.asked.len(), 1, "it was asked");
    let refused = served(host, NO_COMMANDS, "allow-once", &[MAKE])?;
    assert!(!refused.made, "no model.command, no host command");
    assert!(refused.asked.is_empty(), "nothing to ask about");
    assert_eq!(
        refused.reply.member("/result/stopReason"),
        Some(&json!("refusal"))
    );
    Ok(())
}

/// `allow-once` is asked again for the next step; `allow-always` is not, for the
/// rest of this prompt.
#[cfg(unix)]
#[test]
fn sim_acp_permission_allow_always_asks_once_for_the_prompt() -> TestResult {
    let docker = scratch("acp-always")?;
    std::fs::write(docker.join(".dockerenv"), "")?;
    let host = Host {
        isolation: proven(&docker)?.0,
        wait: DEFAULT_WAIT,
    };
    let steps = [r#"{"command":"touch first.txt"}"#, MAKE];
    for (option, asks) in [("allow-once", 2), ("allow-always", 1)] {
        let served = served(host, FULL, option, &steps)?;
        assert!(served.made, "{option} ran both steps: {}", served.reply);
        assert_eq!(served.asked.len(), asks, "{option}");
    }
    Ok(())
}

/// A new prompt holds no standing allow: a step whose session is gone is neither
/// asked nor run.
#[test]
fn sim_acp_updates_a_new_prompt_holds_no_standing_allow() {
    let book: Book = Mutex::new(BTreeMap::new());
    let mut requests = 0;
    let mut out = Vec::new();
    let faults = Faults::operator(None);
    let mut updates = Updates::new(
        &mut out,
        "only",
        &book,
        1,
        DEFAULT_WAIT,
        &mut requests,
        faults,
    );
    assert_eq!(updates.permit_step(0, "touch made.txt"), Approval::Decline);
    assert!(out.is_empty(), "no request was written");
}

/// A stream whose first write fails and every later one lands.
#[derive(Default)]
struct FailsOnce {
    /// Whether the one fault has happened.
    failed: bool,
    /// What the later writes put on the stream.
    taken: Vec<u8>,
}

impl Write for FailsOnce {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.failed {
            self.failed = true;
            return Err(io::Error::other("the client is gone"));
        }
        self.taken.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The first write fault ends the stream: nothing follows it, and the prompt's
/// reply is that fault.
#[test]
fn sim_acp_updates_a_failed_write_ends_the_stream() {
    let book: Book = Mutex::new(BTreeMap::new());
    let mut requests = 0;
    let mut out = FailsOnce::default();
    let faults = Faults::operator(None);
    let mut updates = Updates::new(
        &mut out,
        "only",
        &book,
        1,
        DEFAULT_WAIT,
        &mut requests,
        faults,
    );
    updates.message("first");
    updates.message("second");
    let closed = updates.close(json!({})).map_err(|cause| cause.to_string());
    assert_eq!(closed, Err(String::from("the client is gone")));
    assert!(out.taken.is_empty(), "nothing is written after the fault");
}

/// What the reader does to the one waiting ask when `line` arrives: whether it
/// took the frame, whether the ask still waits, and whether it was answered.
fn route(prompt_no: u64, line: &str) -> Result<(bool, bool, bool), SimError> {
    let mut entry = live("/");
    entry.prompts = 2;
    let (answer, answered) = sync_channel(1);
    entry.waiting = Some(Waiting {
        request: String::from("larry-permission-7"),
        prompt_no,
        answer,
    });
    let book: Book = Mutex::new(BTreeMap::from([(String::from("only"), entry)]));
    let taken = mark(line.as_bytes(), &book, &mut Vec::new())?;
    let waiting = locked(&book)?
        .get("only")
        .is_some_and(|kept| kept.waiting.is_some());
    Ok((taken, waiting, answered.try_recv().is_ok()))
}

/// Only the response carrying the ask's id answers it and is spent; a cancel of
/// the asking prompt, a close and the end of input drop the wait, and a cancel of
/// another prompt leaves it waiting.
#[test]
fn sim_acp_permission_the_reader_routes_each_answer_to_its_waiter() -> Result<(), SimError> {
    let mine = r#"{"jsonrpc":"2.0","id":"larry-permission-7","result":{}}"#;
    let other = r#"{"jsonrpc":"2.0","id":"larry-permission-8","result":{}}"#;
    let numbered = r#"{"jsonrpc":"2.0","id":7,"result":{}}"#;
    let cancel = r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"only"}}"#;
    let close =
        r#"{"jsonrpc":"2.0","id":1,"method":"session/close","params":{"sessionId":"only"}}"#;
    assert_eq!(route(2, mine)?, (true, false, true), "answered and spent");
    assert_eq!(route(2, other)?, (false, true, false), "another id");
    assert_eq!(route(2, numbered)?, (false, true, false), "a number");
    assert_eq!(route(2, cancel)?, (false, false, false), "its prompt");
    assert_eq!(route(1, cancel)?, (false, true, false), "an earlier prompt");
    assert_eq!(route(1, close)?, (false, false, false), "closed");
    let mut entry = live("/");
    let (answer, _answered) = sync_channel(1);
    entry.waiting = Some(Waiting {
        request: String::from("larry-permission-1"),
        prompt_no: 1,
        answer,
    });
    let book: Book = Mutex::new(BTreeMap::from([(String::from("only"), entry)]));
    abandon_all(&book);
    assert!(
        locked(&book)?
            .get("only")
            .is_some_and(|kept| kept.waiting.is_none()),
        "the client is gone"
    );
    Ok(())
}

/// The wait is 1 to 86,400,000 milliseconds, ten minutes when unset; anything
/// else refuses the start.
#[test]
fn sim_acp_permission_the_wait_is_a_bounded_number_of_milliseconds() -> Result<(), SimError> {
    let read = |value: Option<&str>| {
        let value = value.map(str::to_owned);
        wait(&move |name: &str| {
            assert_eq!(name, "LARRY_ACP_PERMISSION_MS");
            value.clone()
        })
    };
    assert_eq!(read(None)?, Duration::from_secs(600));
    assert_eq!(read(Some("1"))?, Duration::from_millis(1));
    assert_eq!(read(Some("86400000"))?, Duration::from_secs(86_400));
    for bad in ["0", "86400001", "-1", "1.5", "ten", ""] {
        let refused = read(Some(bad)).map_err(|cause| (cause.kind(), cause.to_string()));
        assert_eq!(
            refused,
            Err((
                io::ErrorKind::InvalidInput,
                format!(
                    "LARRY_ACP_PERMISSION_MS must be a number of milliseconds from 1 to 86400000, not {bad:?}"
                )
            )),
            "{bad:?}"
        );
    }
    Ok(())
}

/// A title is the first line, at most 256 characters, marked only when
/// something is left out.
#[test]
fn sim_acp_updates_a_title_marks_what_it_leaves_out() {
    for len in [1_usize, 255, 256, 257, 4096] {
        let command = "é".repeat(len);
        let shown = "é".repeat(len.min(256));
        let mark = if len > 256 { " […]" } else { "" };
        assert_eq!(title(&command), format!("{shown}{mark}"), "{len}");
    }
    assert_eq!(title("echo a\n"), "echo a", "a final newline hides nothing");
    assert_eq!(title("echo a\nrm b"), "echo a […]", "a second line");
}
