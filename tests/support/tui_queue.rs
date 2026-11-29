//! Queued turns and `/stop` through the shipped `larry` binary on a real PTY
//! (larry#262). Included by `e2e_journey` so the PTY harness it needs compiles
//! once: a second target over the same support would leave most helpers unused.
//! The mock model stands in for the gateway, so no test makes a paid call.

use super::{ASK, READY, background_kill_journey, frame, scripted};
use crate::pty::Journey;

/// Queued turns send in order: while the model's command runs, two more
/// tasks queue from the composer and each starts when the last ends.
#[test]
fn tui_journey_queued_turns_send_in_order() -> Journey {
    let replies = [
        r#"{"command":"sleep 2"}"#,
        r#"{"done":"first done"}"#,
        r#"{"done":"second done"}"#,
        r#"{"done":"third done"}"#,
    ];
    let ran = frame(scripted(7, &replies), |pty, mock, _| {
        pty.wait_for(READY)?;
        pty.send("first task\r")?;
        pty.wait_for(ASK)?;
        pty.send("y")?;
        pty.wait_for("esc to interrupt")?;
        pty.send("second task\r")?;
        pty.send("third task\r")?;
        pty.wait_for("queued 1: second task")?;
        pty.wait_for("first done")?;
        pty.wait_for("second done")?;
        pty.wait_for("third done")?;
        assert_eq!(mock.served(), 4, "the command, then one done per turn");
        Ok(())
    })?;
    assert!(
        ran.status.success(),
        "Ctrl+C on an empty box exits 0: {}",
        ran.status
    );
    Ok(())
}

/// The popup and the history through the shipped binary (larry#784): `/st`, Down, Tab,
/// Enter runs `/stop`, and Up twice past a recalled `/help` runs it again.
#[test]
fn tui_journey_a_completed_popup_row_runs_that_command() -> Journey {
    let idle = "No background command is running.";
    let ran = frame(scripted(7, &[r#"{"done":"unused"}"#]), |pty, mock, _| {
        pty.wait_for(READY)?;
        pty.send("/st")?;
        pty.wait_for("end background commands")?;
        pty.send("\x1b[B\t\r")?;
        pty.wait_for(idle)?;
        pty.send("/help\r")?;
        pty.wait_for("/ps lists background commands")?;
        pty.send("\x1b[A\x1b[A\r")?;
        pty.wait_for(idle)?;
        assert_eq!(mock.served(), 0, "no command reaches the model");
        Ok(())
    })?;
    assert!(
        ran.status.success(),
        "Ctrl+C on an empty box exits 0: {}",
        ran.status
    );
    Ok(())
}

/// A typed draft through the shipped binary (larry#810): Up over it recalls `/help`, Down
/// gives it back, and Enter sends those words to the model.
#[test]
fn tui_journey_up_then_down_gives_the_draft_back() -> Journey {
    const DRAFT: &str = "keep this draft";
    let ran = frame(
        scripted(7, &[r#"{"done":"draft sent"}"#]),
        |pty, mock, _| {
            pty.wait_for(READY)?;
            pty.send("/help\r")?;
            pty.wait_for("/ps lists background commands")?;
            pty.send(DRAFT)?;
            pty.send("\x1b[A\x1b[B\r")?;
            pty.wait_for("draft sent")?;
            let sent = mock.requests();
            assert!(
                sent.iter()
                    .any(|body| String::from_utf8_lossy(body).contains(DRAFT)),
                "the draft is the task the model gets"
            );
            Ok(())
        },
    )?;
    assert!(
        ran.status.success(),
        "Ctrl+C on an empty box exits 0: {}",
        ran.status
    );
    Ok(())
}

/// `/stop` ends the running command's process group: the mock model asks
/// for a command with a background member, the person approves it, `/ps` lists it,
/// `/stop` kills the whole group, the frame says Interrupted, the background pid is
/// gone, and Ctrl+C exits 0.
#[test]
fn tui_journey_stop_ends_the_running_command() -> Journey {
    let ran = background_kill_journey(
        |pty| {
            pty.send("/ps\r")?;
            pty.wait_for("background command")?;
            pty.send("/stop\r")?;
            pty.wait_for("Interrupted")
        },
        "the stop",
    )?;
    assert!(
        ran.status.success(),
        "Ctrl+C on an empty box exits 0: {}",
        ran.status
    );
    Ok(())
}
