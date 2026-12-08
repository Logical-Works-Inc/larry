//! Binary journeys for the executor host fence controls (larry#215, ADR 0121).

use std::ffi::OsStr;

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
#[path = "support/origin.rs"]
mod origin;
#[path = "support/sealed_report.rs"]
mod sealed_report;

use larry_cli::spawn_larry_args;
use origin::fixture;
use sealed_report::{denial_lines, report_of};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn run_with_control(control: &str) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    run_commands(r#"[["true"]]"#, control)
}

/// `larry exec` of the `acceptance` commands, and any members written after them, under the
/// host fence action `control`.
fn run_commands(
    acceptance: &str,
    control: &str,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let (state, origin) = fixture()?;
    let task = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":{acceptance}}}"#,
        origin.path().display()
    );
    let env = [
        ("LARRY_STATE_DIR", state.path().as_os_str()),
        ("LARRY_FENCE_CONTROL", OsStr::new(control)),
    ];
    Ok(spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?)
}

#[test]
fn executor_withdraws_the_current_operation_before_dispatch() -> TestResult {
    let output = run_with_control("revoke")?;
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(2));
    assert!(
        denial_lines(&report)?
            .iter()
            .any(|line| line.contains("revoked by name")),
        "the sealed report must name the withdrawal: {report}"
    );
    Ok(())
}

#[test]
fn executor_epoch_advance_fences_the_admitted_operation() -> TestResult {
    let output = run_with_control("advance")?;
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(2));
    assert!(
        denial_lines(&report)?.iter().any(|line| {
            line.contains("security epoch")
                || line.contains("SecurityEpoch")
                || line.contains("stale authority")
        }),
        "the sealed report must name the stale epoch: {report}"
    );
    Ok(())
}

/// Each acceptance command is its own effect (larry#768): a withdrawal after the first command
/// stops the second before it spawns, so the change holds the first command's file alone and the
/// rejected report names the withdrawal (ADR 0201).
#[test]
fn revoke_after_command_one_of_three_spawns_no_more() -> TestResult {
    let output = run_commands(
        r#"[["touch","first"],["touch","second"],["touch","third"]]"#,
        "revoke-after:1",
    )?;
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(2), "a stopped run is rejected");
    let results = report
        .get("results")
        .and_then(lgwks_std::json::Value::as_array)
        .ok_or("results missing")?;
    assert_eq!(results.len(), 1, "one command ran: {report}");
    assert_eq!(
        report
            .get("accepted")
            .and_then(lgwks_std::json::Value::as_bool),
        Some(false),
        "a stopped run is never accepted: {report}"
    );
    let diff = report
        .get("diff")
        .and_then(lgwks_std::json::Value::as_str)
        .ok_or("diff missing")?;
    assert!(diff.contains("b/first"), "the first command ran: {diff}");
    assert!(
        !diff.contains("b/second") && !diff.contains("b/third"),
        "no later command spawned: {diff}"
    );
    assert!(
        denial_lines(&report)?
            .iter()
            .any(|line| line.contains("revoked by name")),
        "the sealed report must name the withdrawal: {report}"
    );
    Ok(())
}

/// The proof commands are one effect after the last command (larry#768): whichever member asks
/// for them, a withdrawal there runs none, and the rejected report seals no proof.
#[test]
fn revoke_after_the_last_command_spawns_no_proof_command() -> TestResult {
    for proof in [
        r#"{"journeys":[["true"]]}"#,
        r#"{"numbers":[{"claim":"speed","name":"n","command":["true"]}]}"#,
        r#"{"mutants":{"command":["true"],"outcomes":"outcomes.json"}}"#,
    ] {
        let members = format!(r#"[["true"]],"proof":{proof}"#);
        let output = run_commands(&members, "revoke-after:1")?;
        let report = report_of(&output)?;
        assert_eq!(output.status.code(), Some(2), "{proof}: {report}");
        assert!(report.get("proof").is_none(), "{proof}: {report}");
        assert!(
            denial_lines(&report)?
                .iter()
                .any(|line| line.contains("revoked by name")),
            "{proof}: {report}"
        );
    }
    Ok(())
}

/// Each journey is its own effect, counted on from the acceptance commands (larry#770): a
/// withdrawal after the first journey refuses the second, and the report holds no proof.
#[test]
fn a_withdrawal_between_two_journeys_is_refused() -> TestResult {
    let members = r#"[["true"]],"proof":{"journeys":[["true"],["true"]]}"#;
    let output = run_commands(members, "revoke-after:2")?;
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(2), "{report}");
    assert!(report.get("proof").is_none(), "{report}");
    assert!(
        denial_lines(&report)?
            .iter()
            .any(|line| line.contains("revoked by name")),
        "{report}"
    );
    Ok(())
}

/// Each "before" measure is its own effect (larry#770): a withdrawal of the first runs no
/// measure and no command, and the rejected report names the withdrawal and holds no proof.
#[test]
fn revoke_before_the_first_measure_runs_no_command() -> TestResult {
    let members = r#"[["touch","ran"]],"proof":{"numbers":[{"claim":"speed","name":"n","command":["true"]}]}"#;
    let output = run_commands(members, "revoke-before:0")?;
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(2), "{report}");
    assert!(report.get("proof").is_none(), "{report}");
    assert_eq!(
        report
            .get("results")
            .and_then(lgwks_std::json::Value::as_array)
            .map(Vec::len),
        Some(0),
        "{report}"
    );
    assert!(
        denial_lines(&report)?
            .iter()
            .any(|line| line.contains("revoked by name")),
        "{report}"
    );
    Ok(())
}

/// The most commands one task may carry all run and are accepted: the run's budget covers the
/// task's effect and every command's (larry#768).
#[test]
fn every_command_of_the_largest_task_is_admitted() -> TestResult {
    let commands = format!("[{}]", [r#"["true"]"#; 16].join(","));
    let output = run_commands(&commands, "authenticate:0")?;
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(0), "{report}");
    assert_eq!(
        report
            .get("results")
            .and_then(lgwks_std::json::Value::as_array)
            .map(Vec::len),
        Some(16),
        "{report}"
    );
    Ok(())
}

#[test]
fn executor_reauthenticates_at_the_reported_epoch_before_dispatch() -> TestResult {
    let output = run_with_control("authenticate:0")?;
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(0));
    assert!(
        report
            .get("accepted")
            .and_then(lgwks_std::json::Value::as_bool)
            .ok_or("accepted flag missing")?,
        "re-authentication must preserve the admitted owner reach: {report}"
    );
    Ok(())
}
