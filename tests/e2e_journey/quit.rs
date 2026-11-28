//! A quit never waits on the work it stops (larry#522, ADR 0153): the shipped binary on a real
//! terminal is quit with Ctrl+D while a command sleeps for ten minutes, and again while the
//! gateway holds its reply and never answers. Each time the process leaves inside the bound
//! with exit 0, and nothing of the command's process group is left.
//! Requirement: ephemerality and cancellation (POSIX.1-2024 `killpg`).

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::journey::{ask, background_pid, operator, scripted, working};
use super::mock_model::{self, Config, Fault};
use super::origin::fixture;
use super::pty::deadline::await_event;
use super::pty::{Journey, Pty, alive};

/// The bound of ADR 0153: past it a session still running is left to process exit.
const QUIT_BOUND: Duration = Duration::from_secs(5);
/// Ctrl+D: quits from an empty composer, a running session included.
const END_OF_INPUT: &str = "\x04";

/// Whether any process is left in the process group `pgid`.
fn group_left(pgid: &str) -> Journey<bool> {
    Ok(Command::new("pgrep")
        .args(["-g", pgid])
        .stdout(Stdio::null())
        .status()?
        .success())
}

/// Types Ctrl+D, reads the terminal to its end and prints how long the process took to leave.
/// Its exit status must be 0, which a session left behind at the bound never gives.
fn quit(mut pty: Pty<'_>, during: &str) -> Journey {
    let sent = Instant::now();
    pty.send(END_OF_INPUT)?;
    let (status, _) = pty.finish()?;
    let took = sent.elapsed();
    assert!(status.success(), "a quit {during} exits 0: {status}");
    assert!(took < QUIT_BOUND, "a quit {during} took {took:?}");
    let mut figures = std::io::stderr().lock();
    writeln!(
        figures,
        "{{\"quit\":\"{during}\",\"exit_ms\":{}}}",
        took.as_millis()
    )?;
    Ok(())
}

/// The command's group dies with the quit: its shell and its background member.
#[test]
fn tui_journey_quit_mid_command_returns_the_prompt_and_leaves_no_child() -> Journey {
    let replies = [r#"{"command":"echo $$ > shell.pid; sleep 600 & echo $! > bg.pid; sleep 600"}"#];
    let (state, work) = fixture()?;
    let workspaces = state.path().join("ws");
    mock_model::run(scripted(522, &replies), |mock| -> Journey {
        std::thread::scope(|owner| {
            let mut pty = Pty::open(owner, work.path(), &operator(state.path(), mock))?;
            ask(&mut pty)?;
            pty.send("y")?;
            pty.wait_for("esc to interrupt")?;
            let member = background_pid(&workspaces)?;
            let shell = super::await_tree_text(&workspaces, "shell.pid", "the shell's pid")?;
            assert!(group_left(&shell)?, "the command group {shell} runs");
            quit(pty, "mid-command")?;
            assert!(!group_left(&shell)?, "the group {shell} outlived the quit");
            assert!(!alive(&member)?, "the member {member} outlived the quit");
            Ok(())
        })
    })
}

/// The model call in flight is cancelled: the gateway holds its reply for the whole journey.
#[test]
fn tui_journey_quit_mid_model_call_returns_the_prompt() -> Journey {
    let config = Config {
        script: vec![Some(Fault::Delay)],
        ..Config::seeded(523)
    };
    let (state, work) = fixture()?;
    mock_model::run(config, |mock| -> Journey {
        std::thread::scope(|owner| {
            let mut pty = Pty::open(owner, work.path(), &operator(state.path(), mock))?;
            working(&mut pty)?;
            await_event("the gateway holds the model call", || {
                Ok((mock.served() == 1).then_some(()))
            })?;
            quit(pty, "mid-model call")
        })
    })
}
