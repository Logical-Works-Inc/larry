//! A task that runs for minutes never holds the connection (larry#506).
//!
//! Source: MCP 2025-11-25 and 2026-07-28 (Cancellation, Progress, stdio): a
//! server takes `ping` and `notifications/cancelled` while a request runs,
//! reports progress against the request's token, and shuts down when its input
//! ends. Requirement: larry#506. Before it, one `larry_submit_task` held the
//! connection for its whole run: no ping, no cancel, no second task. Every
//! case drives the shipped binary against the seeded mock model endpoint.

use super::mcp_task::{briefed, connected, operator, provision};
use super::{percentile, workspaces};
use crate::deadline::{PATIENCE, await_group_exit, await_retrying};
use crate::json_at::At;
use crate::mcp_support::{Session, TestResult};
use crate::mock_model::{self, Config, Fault, Handle};
use crate::{origin, ps};
use lgwks_deps::storefront::rusqlite::{self, Connection, OpenFlags};
use lgwks_std::json::{self, Value, json};
use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

/// The longest an answer that must not wait for the task may take. The held
/// command outlives it by far, so only an answer given while it runs passes.
const PROMPT: Duration = Duration::from_secs(10);
/// A command that outlives every assertion made while it runs.
const HELD: &str = "sleep 300";
/// The per-command and model timeout: it ends what a broken server never would.
const TIMEOUT_MS: &str = "60000";
/// Tasks the server runs and holds waiting before it refuses one: 4 and 16.
const ADMITTED: u32 = 20;
/// Pings timed while a command runs.
const PINGS: usize = 500;

/// A provisioned server over a fresh origin; after `body`, nothing a task made is left.
fn served(
    seed: u64,
    script: Vec<Option<Fault>>,
    body: impl FnOnce(Session, &Path, &Path, &Handle) -> TestResult<()>,
) -> TestResult<()> {
    let state = origin::TempDir::new()?;
    let (_, repo) = origin::fixture()?;
    provision(state.path(), repo.path())?;
    let config = Config {
        script,
        ..Config::seeded(seed)
    };
    mock_model::run(config, |handle: &Handle| -> TestResult<()> {
        let extra = [
            ("LARRY_EXEC_TIMEOUT_MS", TIMEOUT_MS),
            ("LARRY_MODEL_TIMEOUT_MS", TIMEOUT_MS),
        ];
        let session = connected(&operator(state.path(), handle.addr(), &extra))?;
        body(session, state.path(), repo.path(), handle)
    })?;
    assert_eq!(
        workspaces(state.path())?,
        0,
        "seed {seed}: no workspace is left behind"
    );
    let left: i64 =
        ledger(state.path())?
            .query_row("SELECT COUNT(*) FROM live_groups", [], |row| row.get(0))?;
    assert_eq!(left, 0, "seed {seed}: no process group is left recorded");
    Ok(())
}

/// The ledger under `state`, read-only.
fn ledger(state: &Path) -> TestResult<Connection> {
    Ok(Connection::open_with_flags(
        state.join("executor.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

/// Waits for a command's process group to be recorded: the command is running.
fn running_group(state: &Path) -> TestResult<i32> {
    let connection = ledger(state)?;
    await_retrying("a command's group is recorded", PATIENCE, || {
        let found = connection.query_row("SELECT pid FROM live_groups", [], |row| {
            row.get::<_, i64>(0)
        });
        match found {
            Ok(pid) => Ok(Some(i32::try_from(pid)?)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(cause) => Err(cause.into()),
        }
    })
}

/// Sends one frame without reading a reply.
fn send(session: &mut Session, frame: &Value) -> TestResult<()> {
    session.send(&json::to_vec(frame)?)
}

/// One `tools/call` of `larry_submit_task` under `id`.
fn call(id: &str, repo: &Path, acceptance: &[&str]) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":"larry_submit_task","arguments":briefed(repo, &["README"], acceptance)}})
}

/// `call` carrying `meta` as its params `_meta`.
fn call_with_meta(id: &str, repo: &Path, acceptance: &[&str], meta: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":"larry_submit_task","_meta":meta,
            "arguments":briefed(repo, &["README"], acceptance)}})
}

/// The cancel notification for `id`.
fn cancellation(id: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/cancelled",
        "params":{"requestId":id,"reason":"journey"}})
}

/// Asserts `reply` answers `id` with the typed cancel and nothing sealed.
fn assert_cancelled(reply: &Value, id: &str) -> TestResult<()> {
    assert_eq!(*reply.at("/id")?, id, "the cancelled request: {reply}");
    assert_eq!(*reply.at("/result/isError")?, true, "never a success");
    assert_eq!(
        *reply.at("/result/structuredContent/error/code")?,
        "task_cancelled",
        "the cancel is typed: {reply}"
    );
    assert!(
        reply
            .at("/result/structuredContent")?
            .get("report")
            .is_none(),
        "a cancelled task seals nothing: {reply}"
    );
    Ok(())
}

/// One measured line on standard error.
fn measured(line: &str) -> TestResult<()> {
    std::io::stderr()
        .lock()
        .write_all(format!("{line}\n").as_bytes())?;
    Ok(())
}

/// Ping and tools/list are answered while a task's command runs, a cancel kills
/// that command's process group and answers with a typed cancel, and the server
/// keeps serving.
#[test]
fn ping_and_cancel_are_answered_while_a_task_runs() -> TestResult<()> {
    served(31, Vec::new(), |mut session, state, repo, _| {
        send(&mut session, &call("run", repo, &[HELD]))?;
        let asked = Instant::now();
        send(
            &mut session,
            &json!({"jsonrpc":"2.0","id":"p","method":"ping"}),
        )?;
        let pinged = session.recv()?;
        let ping_took = asked.elapsed();
        assert_eq!(*pinged.at("/id")?, "p", "ping first: {pinged}");
        assert!(ping_took < PROMPT, "ping waited {ping_took:?}");
        let group = running_group(state)?;
        let listed = session.request(&json!({"jsonrpc":"2.0","id":"l","method":"tools/list"}))?;
        assert_eq!(*listed.at("/id")?, "l", "tools/list while it runs");
        let mut micros: Vec<u128> = Vec::with_capacity(PINGS);
        for index in 0..PINGS {
            let sent = Instant::now();
            let reply = session.request(&json!({"jsonrpc":"2.0","id":index,"method":"ping"}))?;
            micros.push(sent.elapsed().as_micros());
            assert_eq!(*reply.at("/id")?, index, "ping {index} while it runs");
        }
        micros.sort_unstable();
        measured(&format!(
            "mcp ping while a task runs: n={PINGS} p50={}us p95={}us p99={}us",
            percentile(&micros, 50)?,
            percentile(&micros, 95)?,
            percentile(&micros, 99)?
        ))?;
        let cancelled_at = Instant::now();
        send(&mut session, &cancellation("run"))?;
        let reply = session.recv()?;
        let cancel_took = cancelled_at.elapsed();
        assert_cancelled(&reply, "run")?;
        assert!(cancel_took < PROMPT, "the cancel waited {cancel_took:?}");
        assert!(
            !lgwks_std::process::process_group_exists(group)?,
            "the group is gone before the answer is sent"
        );
        let after = session.request(&json!({"jsonrpc":"2.0","id":"a","method":"ping"}))?;
        assert_eq!(*after.at("/id")?, "a", "still serving");
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        measured(&format!(
            "mcp while a task runs: ping_ms={} cancel_to_result_ms={}",
            ping_took.as_millis(),
            cancel_took.as_millis()
        ))
    })
}

/// A second task runs to an accepted receipt while the first one's command is
/// still running.
#[test]
fn a_second_task_is_accepted_while_the_first_one_runs() -> TestResult<()> {
    served(32, Vec::new(), |mut session, state, repo, _| {
        send(&mut session, &call("first", repo, &[HELD]))?;
        let group = running_group(state)?;
        let second = session.request(&call("second", repo, &["test -s README"]))?;
        assert_eq!(*second.at("/id")?, "second", "the second task: {second}");
        assert_eq!(*second.at("/result/isError")?, false, "accepted: {second}");
        assert!(
            lgwks_std::process::process_group_exists(group)?,
            "the first task's command is still running"
        );
        send(&mut session, &cancellation("first"))?;
        assert_cancelled(&session.recv()?, "first")?;
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        Ok(())
    })
}

/// With a progress token, each finished command is one notification, strictly
/// increasing, all before the result.
#[test]
fn progress_is_reported_for_each_command_before_the_result() -> TestResult<()> {
    served(33, Vec::new(), |mut session, _, repo, _| {
        send(
            &mut session,
            &call_with_meta(
                "steps",
                repo,
                &["true", "true", "test -s README"],
                &json!({"progressToken":"tok"}),
            ),
        )?;
        for done in 1..=3_u64 {
            let note = session.recv()?;
            assert_eq!(*note.at("/method")?, "notifications/progress", "{note}");
            assert_eq!(*note.at("/params/progressToken")?, "tok", "{note}");
            assert_eq!(*note.at("/params/progress")?, done, "{note}");
            assert_eq!(*note.at("/params/total")?, 3, "{note}");
        }
        let reply = session.recv()?;
        assert_eq!(*reply.at("/id")?, "steps", "{reply}");
        assert_eq!(*reply.at("/result/isError")?, false, "{reply}");
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        Ok(())
    })
}

/// A 2026-07-28 request that is cancelled gets no further message at all, and
/// its command's group is killed.
#[test]
fn a_cancelled_stateless_request_gets_no_further_message() -> TestResult<()> {
    let meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "progressToken": "never-after-cancel"});
    served(34, Vec::new(), |mut session, state, repo, _| {
        send(&mut session, &call_with_meta("quiet", repo, &[HELD], &meta))?;
        let group = running_group(state)?;
        send(&mut session, &cancellation("quiet"))?;
        let found = session.request(&json!({"jsonrpc":"2.0","id":"d",
            "method":"server/discover","params":{"_meta":meta}}))?;
        assert_eq!(*found.at("/id")?, "d", "discover is the next line: {found}");
        await_group_exit(group)?;
        session.close_stdin();
        let more = session.recv_line();
        assert!(more.is_err(), "nothing after the cancel: {more:?}");
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        Ok(())
    })
}

/// End of input cancels the running task: its group dies and the server exits
/// at once instead of running the task out.
#[test]
fn end_of_input_cancels_the_running_task_and_exits() -> TestResult<()> {
    served(35, Vec::new(), |mut session, state, repo, _| {
        send(&mut session, &call("run", repo, &[HELD]))?;
        let group = running_group(state)?;
        let closed = Instant::now();
        let status = session.finish()?;
        let took = closed.elapsed();
        assert_eq!(status.code(), Some(0), "clean exit");
        assert!(took < PROMPT, "exit waited {took:?}");
        assert!(
            !lgwks_std::process::process_group_exists(group)?,
            "no command outlives the server"
        );
        measured(&format!(
            "mcp end of input with a task running: exit_ms={}",
            took.as_millis()
        ))
    })
}

/// A cancel that arrives while the model has not answered ends the task without
/// waiting for the gateway, and no command runs.
#[test]
fn a_cancel_while_the_model_answers_ends_the_task() -> TestResult<()> {
    served(
        36,
        vec![Some(Fault::Delay)],
        |mut session, _, repo, handle| {
            send(&mut session, &call("model", repo, &[HELD]))?;
            await_retrying("the model call is in flight", PATIENCE, || {
                Ok((handle.served() > 0).then_some(()))
            })?;
            let cancelled_at = Instant::now();
            send(&mut session, &cancellation("model"))?;
            let reply = session.recv()?;
            let took = cancelled_at.elapsed();
            handle.release_delayed();
            assert_cancelled(&reply, "model")?;
            assert!(took < PROMPT, "the cancel waited {took:?}");
            assert_eq!(handle.served(), 1, "one call, no retry after a cancel");
            assert_eq!(session.finish()?.code(), Some(0), "clean exit");
            measured(&format!(
                "mcp cancel during a model call: cancel_to_result_ms={}",
                took.as_millis()
            ))
        },
    )
}

/// The server's resident set in KiB, read through the parent of a command it runs.
fn server_rss_kib(command: i32) -> TestResult<u64> {
    let parent = std::process::Command::new("ps")
        .args(["-p", &command.to_string(), "-o", "ppid="])
        .output()?;
    let pid = String::from_utf8(parent.stdout)?;
    let (_, rss) = ps::sample(pid.trim()).ok_or("ps read no server")?;
    Ok(rss)
}

/// The tasks a server holds are bounded: one past the bound is refused at once,
/// a reused in-flight id is refused, and end of input ends them all.
#[test]
fn a_task_past_the_bound_is_refused_at_once() -> TestResult<()> {
    served(37, Vec::new(), |mut session, state, repo, _| {
        for index in 0..ADMITTED {
            send(&mut session, &call(&format!("t{index}"), repo, &[HELD]))?;
        }
        let again = session.request(&call("t0", repo, &[HELD]))?;
        assert_eq!(*again.at("/error/code")?, -32600, "a reused id: {again}");
        let over = session.request(&call("over", repo, &[HELD]))?;
        assert_eq!(*over.at("/id")?, "over", "{over}");
        assert_eq!(
            *over.at("/result/structuredContent/error/code")?,
            "task_overloaded",
            "the bound is typed: {over}"
        );
        let pinged = session.request(&json!({"jsonrpc":"2.0","id":"p","method":"ping"}))?;
        assert_eq!(*pinged.at("/id")?, "p", "still serving at the bound");
        let rss = server_rss_kib(running_group(state)?)?;
        measured(&format!(
            "mcp server with {ADMITTED} tasks held: rss={rss}KiB"
        ))?;
        session.close_stdin();
        let mut ended = 0_u32;
        while let Ok(reply) = session.recv() {
            assert_eq!(
                *reply.at("/result/structuredContent/error/code")?,
                "task_cancelled",
                "{reply}"
            );
            ended = ended.saturating_add(1);
        }
        assert_eq!(ended, ADMITTED, "every held task is answered once");
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        Ok(())
    })
}
