//! Journeys of a receipt's proof through the shipped binary (larry#701, larry#710, ADR 0179): a
//! delegated task runs through `larry exec` with the proof commands it names, and `larry verify`
//! derives the sealed strength again.
//!
//! Source: cargo-mutants' `outcomes.json` and the estate PRs #285 to #291, whose receipts said
//! "accepted" and nothing of what had been tried.
//! Requirement proved: mutants on added lines are counted from the file the run's own command
//! wrote, a claim with no before and after receipt is sealed as bare, only a passing journey
//! counts, and a proof member Larry does not run is refused by name.

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/json_at.rs"]
mod json_at;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
#[path = "support/origin.rs"]
mod origin;

use std::error::Error;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Output;

use json_at::At;
use larry_cli::{spawn_larry_args, stderr_of};
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;
use origin::{commit_all, fixture};

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Runs `larry <args>` over the state directory `state`, with `input` on stdin.
fn larry(state: &Path, args: &[&str], input: &[u8]) -> Result<Output, Box<dyn Error>> {
    let env: [(&str, &OsStr); 1] = [("LARRY_STATE_DIR", state.as_os_str())];
    Ok(spawn_larry_args(args, &env, input)?.wait_with_output()?)
}

/// The one JSON line a command printed.
fn printed(output: &Output) -> Result<Value, Box<dyn Error>> {
    let text = String::from_utf8_lossy(&output.stdout);
    json::from_str::<Value>(&text)
        .map_err(|cause| format!("{cause}: {text:?} {}", stderr_of(output)).into())
}

/// A task that writes `lines` lines to `big.txt` and names `proof`.
fn task(repo: &Path, lines: u64, proof: &Value) -> String {
    json!({
        "repo": repo,
        "base": "HEAD",
        "acceptance": [["sh", "-c", format!("seq {lines} > big.txt")]],
        "proof": proof,
    })
    .to_string()
}

/// larry#701: Larry measures each named number on the base tree and after the change, a claim
/// with no such receipt is sealed as bare, and `larry verify` prints the same strength.
#[test]
fn a_claim_is_bare_until_its_number_is_measured_before_and_after() -> TestResult {
    let (state, repo) = fixture()?;
    let counting = "if [ -f big.txt ]; then wc -l < big.txt; else echo 0; fi";
    let proof = json!({
        "claims": ["speed", "cost"],
        "numbers": [{"claim": "speed", "name": "lines", "command": ["sh", "-c", counting]}],
    });
    let output = larry(
        state.path(),
        &["exec"],
        task(repo.path(), 12, &proof).as_bytes(),
    )?;
    let report = printed(&output)?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "a bare claim is recorded, not refused: {report}"
    );
    assert_eq!(report.at("/proof/numbers/0/before")?, &json!("0"));
    assert_eq!(report.at("/proof/numbers/0/after")?, &json!("12"));
    let sealed = report.at("/proof/strength")?;
    assert_eq!(sealed.get("bare_claims"), Some(&json!(["cost"])));
    assert_eq!(sealed.get("numbers_measured"), Some(&json!(1)));
    let verified = larry(state.path(), &["verify"], report.to_string().as_bytes())?;
    assert_eq!(verified.status.code(), Some(0), "{}", stderr_of(&verified));
    assert_eq!(
        printed(&verified)?.get("proof"),
        Some(sealed),
        "verify prints the strength it derived"
    );
    assert!(
        !repo.path().join("big.txt").exists(),
        "a run never writes its origin"
    );
    Ok(())
}

/// larry#701: of seeded passing and failing journeys, exactly the passing ones are counted.
#[test]
fn sim_only_a_passing_journey_is_counted() -> TestResult {
    for seed in 0..4_u64 {
        let mut rng = Seeded::from_seed(seed);
        let passing = rng.below(4)?;
        let failing = rng.below(4)?.saturating_add(1);
        let (state, repo) = fixture()?;
        let journeys: Vec<Value> = (0..passing)
            .map(|_| json!(["test", "-s", "big.txt"]))
            .chain((0..failing).map(|_| json!(["test", "-s", "absent"])))
            .collect();
        let document = task(repo.path(), 3, &json!({"journeys": journeys}));
        let report = printed(&larry(state.path(), &["exec"], document.as_bytes())?)?;
        assert_eq!(
            report.at("/proof/strength/journeys_passed")?,
            &json!(passing),
            "seed {seed}: {report}"
        );
    }
    Ok(())
}

/// A cargo-mutants outcomes file that caught `caught` mutants on the first lines of `file` and
/// missed one on the line after them.
fn outcomes(file: &str, caught: u64) -> String {
    let entry = |line: u64, summary: &str| {
        json!({
            "scenario": {"Mutant": {
                "file": file,
                "span": {"start": {"line": line, "column": 1}},
                "replacement": "()",
                "name": format!("{file}:{line}: replace part with ()"),
            }},
            "summary": summary,
        })
    };
    let mut entries = vec![json!({"scenario": "Baseline", "summary": "Success"})];
    entries.extend((1..=caught).map(|line| entry(line, "CaughtMutant")));
    entries.push(entry(caught.saturating_add(1), "MissedMutant"));
    json!({"outcomes": entries}).to_string()
}

/// larry#710: Larry runs the mutation command, seals what its outcomes file says about the added
/// lines, and `larry verify` counts them again. A file already in the tree is no receipt.
#[test]
fn a_task_with_a_mutation_run_seals_the_mutants_it_caught() -> TestResult {
    let (state, repo) = fixture()?;
    std::fs::write(repo.path().join("ran.json"), outcomes("big.txt", 3))?;
    commit_all(repo.path(), "outcomes")?;
    let command = json!(["cp", "ran.json", "out.json"]);
    let proof = json!({"mutants": {"command": command, "outcomes": "out.json"}});
    let output = larry(
        state.path(),
        &["exec"],
        task(repo.path(), 12, &proof).as_bytes(),
    )?;
    let report = printed(&output)?;
    assert_eq!(output.status.code(), Some(0), "{report}");
    let sealed = report.at("/proof/strength")?;
    assert_eq!(sealed.get("changed_lines"), Some(&json!(12)), "{sealed}");
    assert_eq!(sealed.get("mutants_sampled"), Some(&json!(4)), "{sealed}");
    assert_eq!(sealed.get("mutants_killed"), Some(&json!(3)), "{sealed}");
    let verified = larry(state.path(), &["verify"], report.to_string().as_bytes())?;
    assert_eq!(verified.status.code(), Some(0), "{}", stderr_of(&verified));
    assert_eq!(printed(&verified)?.get("proof"), Some(sealed));

    let stale = json!({"mutants": {"command": ["true"], "outcomes": "ran.json"}});
    let output = larry(
        state.path(),
        &["exec"],
        task(repo.path(), 12, &stale).as_bytes(),
    )?;
    let report = printed(&output)?;
    assert_eq!(
        report.at("/proof/strength/mutants_sampled")?,
        &json!(0),
        "{report}"
    );
    assert_eq!(
        report.at("/proof/mutants/fault")?,
        &json!("the outcomes file was there before the mutation command ran")
    );
    Ok(())
}

/// larry#701: a member this version does not run is refused before anything runs, never sealed
/// as if it had been tried.
#[test]
fn a_proof_member_larry_does_not_run_is_refused_by_name() -> TestResult {
    let (state, repo) = fixture()?;
    let proof = json!({"fuzz": {"command": ["true"]}});
    let output = larry(
        state.path(),
        &["exec"],
        task(repo.path(), 3, &proof).as_bytes(),
    )?;
    assert_eq!(output.status.code(), Some(1), "{}", stderr_of(&output));
    assert!(
        stderr_of(&output).contains("proof is invalid at proof"),
        "{}",
        stderr_of(&output)
    );
    assert!(output.stdout.is_empty(), "nothing is sealed");
    Ok(())
}
