//! Journeys of the proof floor through the shipped binary (larry#301, ADR 0171): an operator
//! sets a repo's floor with `larry floor`, a delegated task runs through `larry exec` with the
//! proof commands it names, and `larry verify` derives the sealed strength again.
//!
//! Source: cargo-mutants' `outcomes.json` and the estate PRs #285 to #291, which changed 500
//! to 1,300 lines and sampled 1 to 4 mutants each.
//! Requirement proved: a run under the repo's floor for the size of its diff is sealed as
//! rejected naming the floor, the same change passes at the floor, the floor binds only its
//! own tenant and repo, and a claim with no before and after receipt is sealed as bare.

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
use origin::{TempDir, commit_all, fixture};

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Runs `larry <args>` over the state directory `state` as `tenant`, with `input` on stdin.
fn larry(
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

/// Sets the floor of `repo`: mutants per 100 changed lines, percent killed and journeys.
fn set_floor(state: &Path, repo: &Path, floor: [&str; 3]) -> TestResult {
    let root = repo.to_string_lossy().into_owned();
    let [mutants, killed, journeys] = floor;
    let output = larry(
        state,
        None,
        &["floor", &root, mutants, killed, journeys],
        b"",
    )?;
    assert!(
        output.status.success(),
        "larry floor: {}",
        stderr_of(&output)
    );
    Ok(())
}

/// A cargo-mutants outcomes file that caught `caught` mutants on the first lines of `file`.
fn outcomes(file: &str, caught: u64) -> String {
    let mut entries = vec![json!({"scenario": "Baseline", "summary": "Success"})];
    entries.extend((1..=caught).map(|line| {
        json!({
            "scenario": {"Mutant": {
                "file": file,
                "span": {"start": {"line": line, "column": 1}},
                "replacement": "()",
                "name": format!("{file}:{line}: replace part with ()"),
            }},
            "summary": "CaughtMutant",
        })
    }));
    json!({"outcomes": entries}).to_string()
}

/// An origin holding an outcomes file for each count of `counts`, as `<count>.json`.
fn origin_with(counts: &[u64]) -> Result<(TempDir, TempDir), Box<dyn Error>> {
    let (state, repo) = fixture()?;
    for count in counts {
        std::fs::write(
            repo.path().join(format!("{count}.json")),
            outcomes("big.txt", *count),
        )?;
    }
    commit_all(repo.path(), "outcomes")?;
    Ok((state, repo))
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

/// The mutation command that leaves `<count>.json` at the path the task names.
fn mutants(count: u64) -> Value {
    json!({"command": ["cp", format!("{count}.json"), "out.json"], "outcomes": "out.json"})
}

/// Runs `document` through `larry exec` and returns its exit code and report.
fn exec(
    state: &Path,
    tenant: Option<&str>,
    document: &str,
) -> Result<(Option<i32>, Value), Box<dyn Error>> {
    let output = larry(state, tenant, &["exec"], document.as_bytes())?;
    Ok((output.status.code(), printed(&output)?))
}

/// The sealed strength of `report`.
fn strength(report: &Value) -> Result<&Value, Box<dyn Error>> {
    Ok(report.at("/proof/strength")?)
}

/// larry#301: a 1,000-line diff with 2 sampled mutants is refused naming the floor; the same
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
        let sealed = strength(&report)?;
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
        let verified = larry(
            state.path(),
            None,
            &["verify"],
            report.to_string().as_bytes(),
        )?;
        assert_eq!(verified.status.code(), code, "{}", stderr_of(&verified));
        assert_eq!(
            printed(&verified)?.get("proof"),
            Some(sealed),
            "verify prints the strength it derived"
        );
    }
    Ok(())
}

/// larry#301: seeded diff sizes need exactly the share of mutants the floor names, rounded up,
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

/// larry#301: Larry measures each named number on the base tree and after the change, and a
/// claim with no such receipt is sealed as bare.
#[test]
fn a_claim_is_bare_until_its_number_is_measured_before_and_after() -> TestResult {
    let (state, repo) = fixture()?;
    let counting = "if [ -f big.txt ]; then wc -l < big.txt; else echo 0; fi";
    let proof = json!({
        "claims": ["speed", "cost"],
        "numbers": [{"claim": "speed", "name": "lines", "command": ["sh", "-c", counting]}],
    });
    let (status, report) = exec(state.path(), None, &task(repo.path(), 12, &proof))?;
    assert_eq!(
        status,
        Some(0),
        "a bare claim is recorded, not refused: {report}"
    );
    assert_eq!(report.at("/proof/numbers/0/before")?, &json!("0"));
    assert_eq!(report.at("/proof/numbers/0/after")?, &json!("12"));
    let sealed = strength(&report)?;
    assert_eq!(sealed.get("bare_claims"), Some(&json!(["cost"])));
    assert_eq!(sealed.get("numbers_measured"), Some(&json!(1)));
    assert_eq!(
        sealed.get("changed_lines"),
        Some(&json!(12)),
        "the before measurement leaves the change alone"
    );
    Ok(())
}

/// larry#301: an outcomes file that is there before the mutation command ran is not its
/// receipt, so a tree that carries its own outcomes proves nothing.
#[test]
fn an_outcomes_file_the_command_did_not_write_proves_nothing() -> TestResult {
    let (state, repo) = origin_with(&[10])?;
    set_floor(state.path(), repo.path(), ["1", "0", "0"])?;
    let proof = json!({"mutants": {"command": ["true"], "outcomes": "10.json"}});
    let (status, report) = exec(state.path(), None, &task(repo.path(), 100, &proof))?;
    assert_eq!(status, Some(2), "{report}");
    assert_eq!(
        strength(&report)?.get("mutants_sampled"),
        Some(&json!(0)),
        "{report}"
    );
    assert!(
        report
            .member("/proof/mutants/fault")
            .and_then(Value::as_str)
            .is_some_and(|fault| fault.contains("before the mutation command ran")),
        "{report}"
    );
    Ok(())
}

/// larry#301: a floor binds its own tenant's runs under its own root, and a task that names no
/// proof under a floor is refused; `larry floor` shows the row it holds.
#[test]
fn a_floor_binds_only_its_tenant_and_repo() -> TestResult {
    let (state, repo) = fixture()?;
    let plain = |at: &Path| {
        json!({"repo": at, "base": "HEAD", "acceptance": [["sh", "-c", "echo a > a"]]}).to_string()
    };
    let root = repo.path().to_string_lossy().into_owned();
    let none = larry(state.path(), None, &["floor", &root], b"")?;
    assert_eq!(printed(&none)?.get("floor"), Some(&Value::Null));
    set_floor(state.path(), repo.path(), ["1", "50", "1"])?;
    let shown = larry(state.path(), None, &["floor", &root], b"")?;
    assert_eq!(
        printed(&shown)?.get("floor"),
        Some(&json!({"mutants_per_100_lines": 1, "killed_percent": 50, "journeys": 1}))
    );
    let (status, report) = exec(state.path(), None, &plain(repo.path()))?;
    assert_eq!(status, Some(2), "{report}");
    assert_eq!(strength(&report)?.get("mutants_sampled"), Some(&json!(0)));
    // The local door allows a repo with no root row for a tenant that holds none.
    let (_, report) = exec(state.path(), Some("other"), &plain(repo.path()))?;
    assert_eq!(
        report.member("/proof/floor"),
        Some(&Value::Null),
        "another tenant has no floor: {report}"
    );
    for bad in [
        ["floor", root.as_str(), "1001", "50", "1"],
        ["floor", root.as_str(), "1", "101", "1"],
        ["floor", root.as_str(), "1", "50", "17"],
        ["floor", root.as_str(), "one", "50", "1"],
        ["floor", "relative", "1", "50", "1"],
    ] {
        let refused = larry(state.path(), None, &bad, b"")?;
        assert_eq!(refused.status.code(), Some(1), "{bad:?}");
        assert_eq!(stderr_of(&refused).lines().count(), 1, "{bad:?}");
    }
    let kept = larry(state.path(), None, &["floor", &root], b"")?;
    assert_eq!(
        printed(&kept)?.member("/floor/mutants_per_100_lines"),
        Some(&json!(1)),
        "a refused floor changes nothing"
    );
    let missing = larry(state.path(), None, &["floor"], b"")?;
    assert_eq!(missing.status.code(), Some(1), "floor names a repo");
    assert!(
        !repo.path().join("a").exists(),
        "a run never writes its origin"
    );
    Ok(())
}
