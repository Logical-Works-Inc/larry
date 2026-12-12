//! Terminal input the keyboard does not send (larry#239, larry#576): a paste, focus and mouse
//! reports, a window resize and an environment the settings refuse. Sources: xterm control
//! sequences (bracketed paste mode 2004, focus mode 1004, SGR mouse mode 1006) and POSIX
//! `SIGWINCH`. Requirement: what a terminal reports never submits or types anything the person
//! did not, and a refused setting is shown without its value.

use std::ffi::OsString;
use std::fs::File;
use std::io::Write as _;
use std::os::unix::ffi::OsStringExt as _;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

use super::journey::{QUIT, READY, frame, operator, scripted};
use super::mock_model;
use super::origin::fixture;
use super::pty::{Journey, Pty};
use super::{echo_latencies, nearest_rank, sample};

/// fat-finger and hostile-paste (CWE-150): a pasted block that holds a carriage return and an
/// OSC title sequence waits in the composer. Nothing is submitted, the paste's escape never
/// reaches the terminal and Ctrl+C clears it. Catches a paste dropped, a pasted newline read as
/// Enter, and pasted bytes written to the person's terminal.
#[test]
fn tui_journey_a_pasted_block_waits_in_the_composer() -> Journey {
    let ran = frame(scripted(71, &[]), |pty, mock, _| {
        pty.wait_for(READY)?;
        pty.send("\x1b[200~pasta-9c\rbravo \x1b]0;owned\x07tail-9c\x1b[201~")?;
        pty.wait_for("tail-9c")?;
        let screen = pty.screen_text();
        assert!(
            screen.contains("pasta-9c") && !screen.contains("Working"),
            "the whole paste waits in the composer: {screen}"
        );
        pty.send(QUIT)?;
        pty.wait_for(READY)?;
        assert_eq!(mock.served(), 0, "a pasted newline submits nothing");
        Ok(())
    })?;
    assert!(ran.status.success(), "exits 0: {}", ran.status);
    assert!(
        !ran.wire.contains("\x1b]0;owned"),
        "the pasted title sequence never reaches the terminal"
    );
    Ok(())
}

/// multi-line paste (xterm bracketed paste mode 2004, larry#605): a terminal sends a pasted
/// newline as CR, a Windows clipboard CR LF, a Unix one LF. Each is one line break on the
/// composer and in the task the model gets, and nothing is sent before Enter. Catches the
/// lines of a pasted task joined into one, or a task sent other than as the person saw it.
#[test]
fn tui_journey_a_pasted_task_keeps_its_lines() -> Journey {
    let ran = frame(scripted(81, &[r#"{"done":"read-9c"}"#]), |pty, mock, _| {
        pty.wait_for(READY)?;
        pty.send("\x1b[200~one-9c\rtwo-9c\r\nthree-9c\nfour-9c\x1b[201~")?;
        pty.wait_for("four-9c")?;
        let screen = pty.screen_text();
        let rows: Vec<&str> = screen.lines().collect();
        let first = rows
            .iter()
            .position(|row| row.contains("one-9c"))
            .ok_or("no composer row")?;
        for (below, line) in ["one-9c", "two-9c", "three-9c", "four-9c"]
            .iter()
            .enumerate()
        {
            let row = rows.get(first.saturating_add(below)).ok_or("a row")?;
            let others = row.matches("-9c").count();
            assert!(
                row.contains(line) && others == 1,
                "{line} has the row {below} below the first to itself: {screen}"
            );
        }
        assert_eq!(mock.served(), 0, "a pasted line break submits nothing");
        pty.send("\r")?;
        pty.wait_for("read-9c")?;
        let sent = mock.requests();
        let body = sent.first().ok_or("no request")?;
        assert!(
            String::from_utf8_lossy(body).contains(r"one-9c\ntwo-9c\nthree-9c\nfour-9c"),
            "the model gets the lines the person saw"
        );
        Ok(())
    })?;
    assert!(ran.status.success(), "exits 0: {}", ran.status);
    Ok(())
}

/// Turns the long-transcript journey takes.
const TURNS: usize = 12;
/// Keys it times over that transcript.
const ECHOES: usize = 30;

/// Peak resident KiB of `pid`: `VmHWM` where `/proc` holds it, else the resident size now.
fn peak_kib(pid: &str) -> Journey<u64> {
    match std::fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(status) => status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .and_then(|rest| rest.trim().trim_end_matches(" kB").parse().ok())
            .ok_or_else(|| "no VmHWM".into()),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(sample(pid)?.1),
        Err(cause) => Err(cause.into()),
    }
}

/// long session (CWE-407, CWE-770, larry#523): twelve pasted tasks of 57 KB each make a
/// transcript of thousands of rows. Keys typed over it still reach the screen, their
/// percentiles and the peak resident size are printed, never judged, and a paste past 64 KiB
/// says it was cut. Each task leaves the system prompt and tool schemas room under the mock's
/// 64 KiB body (larry#559 added `finish`). Catches a transcript or a paste that wedges the frame.
#[test]
fn tui_journey_a_long_transcript_takes_keys_and_cuts_a_long_paste() -> Journey {
    let replies: Vec<String> = (0..TURNS)
        .map(|turn| format!(r#"{{"done":"done-{turn}-9c"}}"#))
        .collect();
    let replies: Vec<&str> = replies.iter().map(String::as_str).collect();
    let ran = frame(scripted(83, &replies), |pty, mock, _| {
        pty.wait_for(READY)?;
        let body = "retry boundary ".repeat(3_800);
        for turn in 0..TURNS {
            pty.send(&format!("\x1b[200~{body}tail-{turn}-9c\x1b[201~"))?;
            pty.wait_for(&format!("tail-{turn}-9c"))?;
            pty.send("\r")?;
            pty.wait_for(&format!("done-{turn}-9c"))?;
        }
        assert_eq!(
            mock.served(),
            u64::try_from(TURNS)?,
            "each task reached the model once"
        );
        let latencies = echo_latencies(pty, ECHOES)?;
        let peak = peak_kib(&pty.pid()?)?;
        let mut report = std::io::stderr().lock();
        writeln!(
            report,
            "long transcript: {ECHOES} keys, echo p50 {:.1} ms, p95 {:.1} ms, p99 {:.1} ms, \
             peak RSS {peak} KiB",
            nearest_rank(&latencies, 50)?,
            nearest_rank(&latencies, 95)?,
            nearest_rank(&latencies, 99)?,
        )?;
        pty.send(&format!("\x1b[200~{}\x1b[201~", "w ".repeat(40_000)))?;
        pty.wait_for("The paste was cut")?;
        pty.send(QUIT)?;
        pty.wait_for(READY)
    })?;
    assert!(ran.status.success(), "exits 0: {}", ran.status);
    Ok(())
}

/// noisy-terminal: focus in, focus out and an SGR mouse press and release arrive before the
/// person types. The composer holds only what was typed. Catches a report typed into the task.
#[test]
fn tui_journey_focus_and_mouse_reports_type_nothing() -> Journey {
    let ran = frame(scripted(73, &[]), |pty, _, _| {
        pty.wait_for(READY)?;
        pty.send("\x1b[I\x1b[O\x1b[<0;5;5M\x1b[<0;5;5mafter-focus-9c")?;
        pty.wait_for("after-focus-9c")?;
        let screen = pty.screen_text();
        let row = screen
            .lines()
            .find(|row| row.contains("after-focus-9c"))
            .ok_or("no composer row")?;
        for report in ["[<", "0;5;5", "[I", "[O"] {
            assert!(!row.contains(report), "{report:?} was typed: {row:?}");
        }
        pty.send(QUIT)?;
        pty.wait_for(READY)
    })?;
    assert!(ran.status.success(), "exits 0: {}", ran.status);
    Ok(())
}

/// Sets the width of the terminal `pid` runs on; the kernel then sends it `SIGWINCH`.
fn narrow(pid: &str, columns: u16) -> Journey {
    let found = Command::new("ps")
        .args(["-o", "tty=", "-p", pid])
        .stderr(Stdio::null())
        .output()?;
    let name = String::from_utf8(found.stdout)?;
    let device = File::open(Path::new("/dev").join(name.trim()))?;
    let set = Command::new("stty")
        .args(["cols", &columns.to_string()])
        .stdin(device)
        .status()?;
    assert!(set.success(), "stty set {columns} columns on {name:?}");
    Ok(())
}

/// small-window (POSIX `SIGWINCH`): at 120 columns the chat is a 44-cell column beside the
/// artifact pane, so a 51-cell line wraps; shrunk to 60 columns the pane is gone and the chat
/// takes the whole width, so the line fits one row. Catches a resize that is ignored and a frame
/// that keeps painting at the old width.
#[test]
fn tui_journey_a_narrowed_window_is_laid_out_again() -> Journey {
    let ran = frame(scripted(77, &[]), |pty, _, _| {
        pty.wait_for(READY)?;
        let line = format!("{}-end-9c", "w".repeat(44));
        pty.send(&line)?;
        pty.wait_for("-end-9c")?;
        let wide = pty.screen_text();
        assert!(
            wide.contains("Receipt") && !wide.contains(&line),
            "at 120 columns the pane shows and the line wraps: {wide}"
        );
        narrow(&pty.pid()?, 60)?;
        pty.wait_until("laid out at 60 columns", |screen| {
            screen.contains(&line) && !screen.contains("Receipt")
        })?;
        pty.send(QUIT)?;
        pty.wait_for(READY)
    })?;
    assert!(ran.status.success(), "exits 0: {}", ran.status);
    Ok(())
}

/// broken-environment (CWE-176, CWE-532): a setting that is not UTF-8 is named in the welcome
/// box and again when a task is submitted; its value is never shown and no model is called.
/// Catches a refused setting read as unset, or its bytes echoed to the terminal.
#[test]
fn tui_journey_a_setting_that_is_not_text_is_named_and_runs_nothing() -> Journey {
    let (state, work) = fixture()?;
    let (status, raw) = mock_model::run(
        scripted(79, &[]),
        |mock| -> Journey<(ExitStatus, Vec<u8>)> {
            std::thread::scope(|owner| {
                let mut env = operator(state.path(), mock);
                let value = OsString::from_vec(b"secret-9c\xff".to_vec());
                env.push(("LARRY_POLICY", value));
                let mut pty = Pty::open(owner, work.path(), &env)?;
                pty.wait_for("LARRY_POLICY")?;
                pty.send("write hello.txt\r")?;
                pty.wait_until("refused the task by name", |screen| {
                    screen.matches("LARRY_POLICY").count() >= 2
                })?;
                assert_eq!(mock.served(), 0, "no model call under a refused setting");
                pty.send(QUIT)?;
                pty.finish()
            })
        },
    )?;
    assert!(status.success(), "exits 0: {status}");
    let wire = String::from_utf8_lossy(&raw);
    assert!(
        !wire.contains("secret-9c"),
        "the refused value is never shown"
    );
    Ok(())
}
