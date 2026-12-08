//! The shipped `larry code` journey (larry#828): a person hands the sandbox a program on stdin
//! and reads what it did. Sources: CWE-400 (a program must not run without bound) and CWE-668 (it
//! reaches no file, network or tool the door does not offer). Requirement proved: a program that
//! returns exits 0 with its value and one trace for one seed; a program past a bound exits 2 with
//! a typed `code_bound` event; a door with no tools refuses each call typed; a wrong command line
//! exits 1 with one line.

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/json_at.rs"]
mod json_at;
#[path = "support/larry_guard.rs"]
mod larry_guard;
// `larry_cli` after the supports it draws on: coverage for the profile
// forward, larry_guard for the held child and journal_key for the key file.
#[path = "support/larry_cli.rs"]
mod larry_cli;

use std::error::Error;

use json_at::At as _;
use larry_cli::{spawn_larry_args, stderr_of};
use lgwks_std::json::{Value, json};

/// What every journey returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Runs `larry code` with `args` on `program`: its exit status and report.
fn code(args: &[&str], program: &str) -> Result<(Option<i32>, Value), Box<dyn Error>> {
    let mut words = vec!["code"];
    words.extend_from_slice(args);
    let output = spawn_larry_args(&words, &[], program.as_bytes())?.wait_with_output()?;
    let report = lgwks_std::json::from_str(std::str::from_utf8(&output.stdout)?)
        .map_err(|cause| format!("{cause}: {}", stderr_of(&output)))?;
    Ok((output.status.code(), report))
}

#[test]
fn a_program_returns_its_value_with_one_trace_for_one_seed() -> TestResult {
    let program = "console.log('hello'); return [6 * 7, Math.random(), Date.now()]";
    let (status, first) = code(&["--seed", "5"], program)?;
    assert_eq!(status, Some(0), "{first}");
    assert_eq!(*first.at("/end/returned/0")?, json!(42), "{first}");
    assert_eq!(*first.at("/logs")?, json!(["hello"]), "{first}");
    let (_, again) = code(&["--seed", "5"], program)?;
    assert_eq!(first, again, "one seed, one report");
    let (_, other) = code(&["--seed", "6"], program)?;
    assert_ne!(
        first.at("/end/returned")?,
        other.at("/end/returned")?,
        "another seed, another clock and randomness"
    );
    let (_, unseeded) = code(&[], program)?;
    assert_eq!(*unseeded.at("/seed")?, json!(0), "{unseeded}");
    Ok(())
}

#[test]
fn a_program_over_a_bound_exits_two_with_a_code_bound_event() -> TestResult {
    let (status, report) = code(&[], "const a=[]; for(;;){a.push(new Uint8Array(1<<22))}")?;
    assert_eq!(status, Some(2), "{report}");
    assert_eq!(
        *report.at("/end")?,
        json!({"event": "code_bound", "bound": "memory", "limit": "67108864"}),
        "{report}"
    );
    let long = format!("return 1 //{}", "x".repeat(70_000));
    let (status, report) = code(&[], &long)?;
    assert_eq!(status, Some(2), "{report}");
    assert_eq!(*report.at("/end/bound")?, json!("program"));
    Ok(())
}

#[test]
fn a_door_with_no_tools_refuses_each_call() -> TestResult {
    let (status, report) = code(&[], "await tools.read({path: 'secrets'})")?;
    assert_eq!(status, Some(2), "{report}");
    assert_eq!(
        *report.at("/end")?,
        json!({"threw": "ToolRefused: larry code offers no tools"}),
        "{report}"
    );
    assert_eq!(*report.at("/calls/0/refused")?, json!(true));
    Ok(())
}

#[test]
fn a_wrong_command_line_is_one_line_and_exit_one() -> TestResult {
    for args in [
        &["code", "--seed", "seven"][..],
        &["code", "--sed", "7"][..],
        &["code", "extra"][..],
    ] {
        let output = spawn_larry_args(args, &[], b"return 1")?.wait_with_output()?;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert_eq!(stderr_of(&output).lines().count(), 1, "{args:?}");
    }
    Ok(())
}
