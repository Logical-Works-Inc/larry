//! Journeys of a receipt's proof and the repo's floor through the shipped binary (larry#701,
//! larry#710, larry#711, ADR 0179, ADR 0215): an operator sets a floor with `larry floor`, a
//! delegated task runs through `larry exec` with the proof commands it names, and
//! `larry verify` derives the sealed strength again.
//!
//! Source: cargo-mutants' `outcomes.json` and the estate PRs #285 to #291, which changed 500
//! to 1,300 lines, sampled 1 to 4 mutants each and were called "accepted".
//! Requirement proved: mutants on added lines are counted from the file the run's own command
//! wrote, a claim with no before and after receipt is sealed as bare, only a passing journey
//! counts, a proof member Larry does not run is refused by name, a run under the floor is
//! sealed rejected naming it, and a floor binds only its own tenant and repo.

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/journal_key.rs"]
mod journal_key;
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
use origin::{TempDir, commit_all, fixture};

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Runs `larry <args>` over the state directory `state`, with `input` on stdin.
fn larry(state: &Path, args: &[&str], input: &[u8]) -> Result<Output, Box<dyn Error>> {
    larry_as(state, None, args, input)
}

/// [`larry`] as the named `tenant`.
fn larry_as(
    state: &Path,
    tenant: Option<&str>,
    args: &[&str],
    input: &[u8],
) -> Result<Output, Box<dyn Error>> {
    let mut env: Vec<(&str, &OsStr)> = vec![("LARRY_STATE_DIR", state.as_os_str())];
    if let Some(named) = tenant {
        env.push(("LARRY_TENANT", OsStr::new(named)));
    }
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

/// Sets the floor of `repo`: mutants per 100 changed lines, percent killed and journeys.
fn set_floor(state: &Path, repo: &Path, floor: [&str; 3]) -> TestResult {
    let root = repo.to_string_lossy().into_owned();
    let [mutants, killed, journeys] = floor;
    let output = larry(state, &["floor", &root, mutants, killed, journeys], b"")?;
    assert!(
        output.status.success(),
        "larry floor: {}",
        stderr_of(&output)
    );
    Ok(())
}

/// An origin holding, for each count of `counts`, `<count>.json`: that many caught mutants.
fn origin_with(counts: &[u64]) -> Result<(TempDir, TempDir), Box<dyn Error>> {
    let (state, repo) = fixture()?;
    for &count in counts {
        let mut entries = vec![json!({"scenario": "Baseline", "summary": "Success"})];
        entries.extend((1..=count).map(|line| {
            json!({
                "scenario": {"Mutant": {
                    "file": "big.txt",
                    "span": {"start": {"line": line, "column": 1}},
                    "replacement": "()",
                    "name": format!("big.txt:{line}: replace part with ()"),
                }},
                "summary": "CaughtMutant",
            })
        }));
        std::fs::write(
            repo.path().join(format!("{count}.json")),
            json!({"outcomes": entries}).to_string(),
        )?;
    }
    commit_all(repo.path(), "outcomes")?;
    Ok((state, repo))
}

/// The mutation run that leaves `<count>.json` at the path the task names.
fn mutants(count: u64) -> Value {
    json!({"command": ["cp", format!("{count}.json"), "out.json"], "outcomes": "out.json"})
}

/// Runs `document` through `larry exec` as `tenant` and returns its exit code and report.
fn exec(
    state: &Path,
    tenant: Option<&str>,
    document: &str,
) -> Result<(Option<i32>, Value), Box<dyn Error>> {
    let output = larry_as(state, tenant, &["exec"], document.as_bytes())?;
    Ok((output.status.code(), printed(&output)?))
}

/// larry#711: a 1,000-line diff with 2 sampled mutants is refused naming the floor; the same
/// diff passes with the 50 mutants the floor needs, and `larry verify` agrees both times.
#[test]
fn sim_a_thousand_line_diff_under_the_floor_is_refused_naming_it() -> TestResult {
    let (state, repo) = origin_with(&[2, 50])?;
    set_floor(state.path(), repo.path(), ["5", "60", "0"])?;
    for (count, code, accepted) in [(2_u64, Some(2), false), (50, Some(0), true)] {
        let document = task(repo.path(), 1_000, &json!({"mutants": mutants(count)}));
        let (status, report) = exec(state.path(), None, &document)?;
        assert_eq!(status, code, "{report}");
        assert_eq!(
            report.get("accepted").and_then(Value::as_bool),
            Some(accepted)
        );
        let sealed = report.at("/proof/strength")?;
        assert_eq!(sealed.get("changed_lines"), Some(&json!(1_000)), "{sealed}");
        assert_eq!(sealed.get("mutants_sampled"), Some(&json!(count)));
        assert_eq!(sealed.get("mutants_killed"), Some(&json!(count)));
        let short = if accepted {
            json!([])
        } else {
            json!([
                "mutants: 2 sampled over 1000 changed lines; the repo floor of 5 per 100 changed lines needs 50"
            ])
        };
        assert_eq!(sealed.get("short"), Some(&short));
        let verified = larry(state.path(), &["verify"], report.to_string().as_bytes())?;
        assert_eq!(verified.status.code(), code, "{}", stderr_of(&verified));
        assert_eq!(printed(&verified)?.get("proof"), Some(sealed));
    }
    Ok(())
}

/// larry#711: seeded diff sizes need exactly the share of mutants the floor names, rounded up,
/// and the journeys the floor names, counted only when they pass.
#[test]
fn sim_each_diff_size_needs_its_share_of_mutants_and_its_journeys() -> TestResult {
    for seed in 0..4_u64 {
        let mut rng = Seeded::from_seed(seed);
        let lines = rng.below(400)?.saturating_add(1);
        let needed = lines.saturating_mul(3).div_ceil(100);
        let under = needed.saturating_sub(1);
        let (state, repo) = origin_with(&[under, needed])?;
        set_floor(state.path(), repo.path(), ["3", "100", "1"])?;
        let passing = json!([["test", "-s", "big.txt"]]);
        let failing = json!([["test", "-s", "absent"]]);
        for (count, journeys, accepted) in [
            (needed, &passing, true),
            (under, &passing, false),
            (needed, &failing, false),
        ] {
            let proof = json!({"mutants": mutants(count), "journeys": journeys});
            let (_, report) = exec(state.path(), None, &task(repo.path(), lines, &proof))?;
            assert_eq!(
                report.get("accepted").and_then(Value::as_bool),
                Some(accepted),
                "seed {seed}, {lines} lines, {count} mutants: {report}"
            );
        }
    }
    Ok(())
}

/// larry#711: under a floor, an outcomes file the command did not write samples nothing, so the
/// run is rejected.
#[test]
fn an_outcomes_file_the_command_did_not_write_proves_nothing() -> TestResult {
    let (state, repo) = origin_with(&[10])?;
    set_floor(state.path(), repo.path(), ["1", "0", "0"])?;
    let proof = json!({"mutants": {"command": ["true"], "outcomes": "10.json"}});
    let (status, report) = exec(state.path(), None, &task(repo.path(), 100, &proof))?;
    assert_eq!(status, Some(2), "{report}");
    assert_eq!(report.at("/proof/strength/mutants_sampled")?, &json!(0));
    Ok(())
}

/// larry#711: a floor binds its own tenant's runs under its own root, a task that names no
/// proof under a floor is refused, a bad floor changes nothing, and `larry floor` shows the
/// row it holds.
#[test]
fn a_floor_binds_only_its_tenant_and_repo() -> TestResult {
    let (state, repo) = fixture()?;
    let plain =
        json!({"repo": repo.path(), "base": "HEAD", "acceptance": [["sh", "-c", "echo a > a"]]})
            .to_string();
    let root = repo.path().to_string_lossy().into_owned();
    let none = larry(state.path(), &["floor", &root], b"")?;
    assert_eq!(printed(&none)?.get("floor"), Some(&Value::Null));
    set_floor(state.path(), repo.path(), ["1", "50", "1"])?;
    let shown = larry(state.path(), &["floor", &root], b"")?;
    assert_eq!(
        printed(&shown)?.get("floor"),
        Some(&json!({"mutants_per_100_lines": 1, "killed_percent": 50, "journeys": 1}))
    );
    let (status, report) = exec(state.path(), None, &plain)?;
    assert_eq!(status, Some(2), "{report}");
    assert_eq!(report.at("/proof/strength/mutants_sampled")?, &json!(0));
    // The local door allows a repo with no root row for a tenant that holds none.
    let (_, report) = exec(state.path(), Some("other"), &plain)?;
    assert_eq!(
        report.at("/proof/floor")?,
        &Value::Null,
        "another tenant has no floor: {report}"
    );
    for bad in [
        ["floor", root.as_str(), "1001", "50", "1"],
        ["floor", root.as_str(), "1", "101", "1"],
        ["floor", root.as_str(), "1", "50", "17"],
        ["floor", root.as_str(), "one", "50", "1"],
        ["floor", "relative", "1", "50", "1"],
    ] {
        let refused = larry(state.path(), &bad, b"")?;
        assert_eq!(refused.status.code(), Some(1), "{bad:?}");
        assert_eq!(stderr_of(&refused).lines().count(), 1, "{bad:?}");
    }
    let kept = larry(state.path(), &["floor", &root], b"")?;
    assert_eq!(
        printed(&kept)?.at("/floor/mutants_per_100_lines")?,
        &json!(1),
        "a refused floor changes nothing"
    );
    let missing = larry(state.path(), &["floor"], b"")?;
    assert_eq!(missing.status.code(), Some(1), "floor names a repo");
    assert!(
        !repo.path().join("a").exists(),
        "a run never writes its origin"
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
