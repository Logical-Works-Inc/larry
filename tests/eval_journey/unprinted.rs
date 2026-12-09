//! A `larry eval` arm while nothing reads one of its streams (larry#87, larry#399, larry#527,
//! larry#612). Source: POSIX `EPIPE` on a pipe whose reader has gone. Requirement: an arm that
//! stops with no reader on standard output exits 1, standard error keeps both causes, why the
//! arm stopped and why the card was not printed, and no scored origin is left behind; an origin
//! the arm could not remove is one JSON event on standard error, and with no reader there the
//! card names it and the run exits 1.

use std::ffi::OsString;
use std::io::Write as _;
use std::process::Output;

use super::eval_arm::{
    CLAUDE, FLASH, TestResult, eval_entries, operator, origins_left, spawn_arm, task,
};
use crate::json_at::At;
use crate::mock_model::{Config, Handle};
use crate::temp_dir::TempDir;
use lgwks_std::json::{self, Value, json};

/// A verifier that passes and leaves a file where its origin was, which no cleanup removes:
/// POSIX refuses to open a regular file as a directory (`ENOTDIR`), root or not.
const KEEPS_ITS_ORIGIN: &str = r#"d=$(pwd -P) && cd .. && mv "$d" "$d.moved" && : > "$d""#;

/// One session task whose origin cannot be removed, run through `larry eval` with standard
/// error read or already closed.
fn keep_an_origin(state: &TempDir, read_errors: bool) -> TestResult<Output> {
    let set = json!({"name": "kept", "tasks": [{
        "id": "stuck",
        "files": {"README.md": "# stuck\n"},
        "goal": "write session.txt",
        "path": "session",
        "write": ["session.txt"],
        "acceptance": [KEEPS_ITS_ORIGIN],
    }]})
    .to_string();
    let config = Config {
        contents: vec![
            String::from(r#"{"command":"true"}"#),
            String::from(r#"{"done":"ok"}"#),
        ],
        ..Config::seeded(7)
    };
    crate::mock_model::run(config, |handle: &Handle| {
        let mut env = operator(state, handle.addr(), &FLASH, "3");
        env.push((
            "LARRY_POLICY",
            OsString::from(
                "file.read,file.write,process.spawn,model.invoke,model.command,net.egress",
            ),
        ));
        let mut child = spawn_arm(&env, false)?;
        if !read_errors {
            drop(child.stderr.take().ok_or("child stderr was not piped")?);
        }
        let mut stdin = child.stdin.take().ok_or("child stdin was not piped")?;
        stdin.write_all(set.as_bytes())?;
        drop(stdin);
        Ok(child.wait_with_output()?)
    })
}

/// The events of `stderr` that say an origin was kept, each parsed from its one line.
fn kept_events(stderr: &str) -> TestResult<Vec<Value>> {
    let mut events = Vec::new();
    for line in stderr.lines().filter(|line| line.contains("origin-kept")) {
        events.push(json::from_str::<Value>(line)?);
    }
    Ok(events)
}

/// disconnect: an origin the arm cannot remove is one typed JSON line on standard error and
/// the arm passes; with standard error's reader gone the same origin is named on the card
/// with why the line was not written, and the run exits 1. Catches a dropped event, which
/// left an origin behind with nothing anywhere saying so.
#[test]
fn a_kept_origin_event_that_cannot_be_written_is_on_the_card() -> TestResult {
    let state = TempDir::new()?;
    let read = keep_an_origin(&state, true)?;
    let stderr = String::from_utf8(read.stderr)?;
    assert_eq!(read.status.code(), Some(0), "{stderr}");
    let events = kept_events(&stderr)?;
    assert_eq!(events.len(), 1, "one origin-kept line: {stderr}");
    let event = events.first().ok_or("an origin-kept line")?;
    assert_eq!(event.at("/sweep")?, "origin-kept", "{event}");
    assert!(
        event
            .at("/entry")?
            .as_str()
            .is_some_and(|entry| entry.contains("/eval/origin-")),
        "the origin left behind is named: {event}"
    );
    assert!(event.at("/refused")?.is_string(), "and why: {event}");
    assert!(
        event.at("/state")?.as_str().is_some(),
        "on the channel of its state directory: {event}"
    );
    let card: Value = json::from_slice(&read.stdout)?;
    assert!(card.at("/unreported_origins").is_err(), "{card}");
    assert_eq!(*card.at("/accepted")?, 1, "the verifier passed: {card}");

    let state = TempDir::new()?;
    let unread = keep_an_origin(&state, false)?;
    let card: Value = json::from_slice(&unread.stdout)?;
    assert_eq!(unread.status.code(), Some(1), "{card}");
    assert_eq!(*card.at("/accepted")?, 1, "the scored task stands: {card}");
    assert_eq!(
        *card.at("/complete")?,
        true,
        "every task was scored: {card}"
    );
    assert!(
        card.at("/unreported_origins/0/entry")?
            .as_str()
            .is_some_and(|entry| entry.contains("/eval/origin-")),
        "the card names the origin: {card}"
    );
    assert!(
        card.at("/unreported_origins/0/refused")?.is_string(),
        "why it was kept: {card}"
    );
    assert_eq!(
        card.at("/unreported_origins/0/unwritten")?,
        "Broken pipe (os error 32)",
        "why its line was not written: {card}"
    );
    assert!(origins_left(&state)? >= 1, "it waits for the next sweep");
    Ok(())
}

/// disconnect: the reader of standard output is gone before the arm starts on its set, and
/// the third task fails outside the arm. Catches a scorer that swallows either cause, or
/// exits 0 because the card had nowhere to go.
#[test]
fn a_stopped_arm_whose_card_cannot_be_printed_keeps_both_causes() -> TestResult {
    let broken = json!({
        "id": "broken",
        "files": {"README.md": "# broken\n", "out": "a file where a folder must be\n"},
        "goal": "write broken",
        "write": ["out/0.txt"],
        "acceptance": ["test -s out/0.txt"],
    });
    let tasks = [task("one", 1, &[]), broken, task("never", 1, &[])];
    let set = json!({"name": "unprinted", "tasks": tasks}).to_string();
    let state = TempDir::new()?;
    let output = crate::mock_model::run(Config::seeded(61), |handle: &Handle| {
        let env = operator(&state, handle.addr(), &CLAUDE, "1");
        let mut child = spawn_arm(&env, false)?;
        drop(child.stdout.take().ok_or("child stdout was not piped")?);
        let mut stdin = child.stdin.take().ok_or("child stdin was not piped")?;
        stdin.write_all(set.as_bytes())?;
        drop(stdin);
        let output = child.wait_with_output()?;
        assert_eq!(handle.served(), 1, "the one scored task's call, none after");
        Ok::<_, Box<dyn std::error::Error>>(output)
    })?;
    let stderr = String::from_utf8(output.stderr)?;
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let Some((stopped, unprinted)) = stderr.split_once("; the card was not printed: ") else {
        return Err(format!("both causes in one line: {stderr}").into());
    };
    assert!(
        stopped.contains("broken") && stopped.contains("out/0.txt"),
        "why the arm stopped: {stderr}"
    );
    assert_eq!(
        unprinted.trim_end(),
        "exec output unwritable: Broken pipe (os error 32)",
        "why the card was not printed: {stderr}"
    );
    assert_eq!(eval_entries(&state)?, 0, "no origin or lock stays");
    Ok(())
}
