//! One tenant's model budget across the doors of the shipped binary (larry#672):
//! what `larry exec` spends refuses `larry acp`, and the other way round, on one
//! state directory.
//!
//! Source: CWE-770 (a resource limit holds for every path that spends the
//! resource) and the OpenAI chat-completions `usage` block the mock reports.
//! Requirement proved: a tenant's token budget is one budget, whichever process
//! and door spends it, and a refused door sends the gateway nothing.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::Path;
use std::process::Stdio;

use super::acp_agent::{prompt, said};
use super::acp_session::{SESSION_POLICY, operator, scripted, start};
use super::mock_model::{self, Handle};
use super::origin::fixture;
use super::{TestResult, larry_child};

/// The operator's settings with a token budget one answered call spends.
fn budgeted(state: &Path, mock: &Handle) -> Vec<(&'static str, OsString)> {
    let mut env = operator(state, mock, Some(SESSION_POLICY));
    env.push(("LARRY_MODEL_TOKEN_BUDGET", OsString::from("1")));
    env
}

/// Runs one `larry exec` brief against `repo` and returns everything it printed.
fn exec(env: &[(&str, OsString)], repo: &Path) -> TestResult<String> {
    let task = format!(
        r#"{{"repo":"{}","base":"HEAD","goal":"write the note","files":["note.txt"],"acceptance":[["true"]]}}"#,
        repo.display()
    );
    let pairs: Vec<(&str, &OsStr)> = env
        .iter()
        .map(|pair| (pair.0, pair.1.as_os_str()))
        .collect();
    let (mut child, mut stdin, mut out) = larry_child::start("exec", &pairs, Stdio::piped())?;
    stdin.write_all(task.as_bytes())?;
    drop(stdin);
    let mut printed = String::new();
    out.read_to_string(&mut printed)?;
    child
        .stderr
        .take()
        .ok_or("stderr was not piped")?
        .read_to_string(&mut printed)?;
    child.wait()?;
    Ok(printed)
}

/// Runs one `larry acp` session prompt in `repo` and returns what it said and
/// answered.
fn session(env: &[(&str, OsString)], repo: &Path) -> TestResult<String> {
    let mut acp = start(env)?;
    let id = acp.open(repo)?;
    let (notes, reply) = acp.call(&prompt(2, &id, "say done"))?;
    Ok(format!("{:?} {reply}", said(&notes)))
}

/// A budget `larry exec` spent refuses the next terminal session before the
/// gateway sees a byte (larry#672).
#[test]
fn a_token_budget_spent_by_exec_refuses_the_terminal_session() -> TestResult {
    let (state, repo) = fixture()?;
    let replies = ["a note", r#"{"done":"spent twice"}"#];
    mock_model::run(scripted(5, &replies), |mock| -> TestResult {
        let env = budgeted(state.path(), mock);
        let ran = exec(&env, repo.path())?;
        assert_eq!(mock.served(), 1, "exec spends the budget: {ran}");
        let refused = session(&env, repo.path())?;
        assert_eq!(mock.served(), 1, "the session sends nothing: {refused}");
        assert!(refused.contains("model token budget exceeded"), "{refused}");
        Ok(())
    })
}

/// A budget a terminal session spent refuses a second session and the next
/// `larry exec` brief (larry#672).
#[test]
fn a_token_budget_spent_by_a_session_refuses_every_later_door() -> TestResult {
    let (state, repo) = fixture()?;
    let replies = [r#"{"done":"spent"}"#, "a note"];
    mock_model::run(scripted(7, &replies), |mock| -> TestResult {
        let env = budgeted(state.path(), mock);
        let ran = session(&env, repo.path())?;
        assert_eq!(mock.served(), 1, "the session spends the budget: {ran}");
        let again = session(&env, repo.path())?;
        assert_eq!(mock.served(), 1, "a second session sends nothing: {again}");
        let refused = exec(&env, repo.path())?;
        assert_eq!(mock.served(), 1, "exec sends nothing: {refused}");
        assert!(refused.contains("model token budget exceeded"), "{refused}");
        Ok(())
    })
}
