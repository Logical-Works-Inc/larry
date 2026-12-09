//! The rows of `.github/workflows/ci.yml` that skip on a record of their own inputs, and the checks
//! that read the one test run's report (larry#945, ADR 0265).
//! Source: `actions/cache` (a `lookup-only` restore reports `cache-hit` and downloads nothing; a
//! key is written once) and GitHub Actions job conclusions (a job whose every step is skipped ends
//! success, so the check keeps its name; the implicit `success()` of an `if`). Requirement: a job
//! skips only on a record of its own inputs that a passing push to main wrote, and a report check
//! ends red when the run it reads did not pass.

use std::path::Path;

use crate::ci_fallback_job::{Check, job, workflow};

/// The five jobs that skip on a record, each with the `keys` output that says its record exists
/// and the class key its record is named by.
const SKIPPING: [(&str, &str, &str, &str); 5] = [
    ("lint", "lint-hit", "build", "green-lint-"),
    ("rerank-lint", "rerank-hit", "build", "green-rerank-lint-"),
    ("test", "test-hit", "suite", "green-test-"),
    (
        "e2e-journey-macos",
        "seatbelt-hit",
        "build",
        "green-seatbelt-",
    ),
    ("advisories", "advisories-hit", "lock", "green-advisories-"),
];

/// Requirement (larry#945, ADR 0265): a record is looked up, never restored; a failed lookup runs
/// the job; every step of a skipping job stands behind the lookup; and each job's record is named
/// by the key of its own class.
#[test]
fn a_job_skips_only_on_a_record_of_its_own_inputs() -> Check {
    let text = workflow("ci.yml")?;
    let keys = job(&text, "keys")?;
    assert_eq!(
        keys.matches("uses: actions/cache/restore@").count(),
        SKIPPING.len(),
        "the keys job looks up one record per skipping job"
    );
    assert_eq!(
        keys.matches("lookup-only: true").count(),
        SKIPPING.len(),
        "every lookup downloads nothing"
    );
    assert_eq!(
        keys.matches("continue-on-error: true").count(),
        SKIPPING.len(),
        "a failed lookup is no hit, so the job runs"
    );
    for (name, hit, class, record) in SKIPPING {
        let body = job(&text, name)?;
        let steps = body.matches("\n      - ").count();
        let guards = body
            .matches(&format!("needs.keys.outputs.{hit} != 'true'"))
            .count();
        assert_eq!(
            steps, guards,
            "{name}: every step stands behind the lookup, so a hit ends the job success with nothing run"
        );
        assert!(
            keys.contains(&format!(
                "key: {record}${{{{ steps.keys.outputs.{class} }}}}"
            )),
            "{name}: the lookup names {record} with its class key {class}"
        );
        assert!(
            body.contains(&format!(
                "key: {record}${{{{ needs.keys.outputs.{class} }}}}"
            )),
            "{name}: the record it writes is the one it looks up"
        );
        assert!(
            keys.contains(&format!("{hit}: ${{{{ steps.")),
            "{name}: the keys job publishes {hit}"
        );
    }
    Ok(())
}

/// Requirement: only a passing job on a push to main writes a record, so a pull request never
/// makes a tree look green to the next one, and a failed step never saves (the implicit
/// `success()` of an `if` that names no status function).
#[test]
fn only_a_passing_push_to_main_writes_a_record() -> Check {
    let text = workflow("ci.yml")?;
    let saves = text.matches("uses: actions/cache/save@").count();
    assert_eq!(saves, SKIPPING.len(), "each skipping job saves one record");
    for block in text
        .split("\n      - ")
        .filter(|step| step.contains("actions/cache/save@"))
    {
        // The last step of a job runs on into the comment and the next job: stop at the blank line.
        let step = block.split("\n\n").next().ok_or("a step of the workflow")?;
        assert!(
            step.starts_with("if: ${{ needs.keys.outputs.")
                && step
                    .contains("github.event_name == 'push' && github.ref == 'refs/heads/main' }}")
                && !step.contains("always()")
                && !step.contains("failure()"),
            "a record is saved from a push to main and only after every step passed: {step}"
        );
    }
    Ok(())
}

/// Requirement: the key of a class holds every tracked file the class is built from, so a path
/// it does not name is an input; the lock key moves with the day; an empty key never matches.
#[test]
fn the_class_keys_hash_every_path_they_do_not_name_irrelevant() -> Check {
    let text = workflow("ci.yml")?;
    let keys = job(&text, "keys")?;
    assert!(
        keys.contains("stage=\"$(git ls-files --stage)\"")
            && keys.contains("echo \"suite=$(printf '%s\\n' \"$stage\" | key)\""),
        "the suite key hashes the whole tracked tree, mode and blob of each path"
    );
    assert!(
        keys.contains("grep -v -E $'\\t(docs/|tools/|\\\\.wwfd/|\\\\.keel/|\\\\.github/(CODEOWNERS|workflows/(governance|mutants|mutants-verdict)\\\\.yml)|.*\\\\.md$)'"),
        "the build key drops only the paths the compiler never reads"
    );
    assert!(
        keys.contains("\"$(date -u +%F)\"")
            && keys.contains("rust-toolchain.toml .github/workflows/ci.yml"),
        "the advisory key moves with the day and holds this file"
    );
    assert!(
        keys.contains("echo \"${h:-none-$GITHUB_RUN_ID}\""),
        "an empty hash becomes a key no record holds"
    );
    Ok(())
}

/// Requirement (larry#945, ADR 0265): the build never reads a file the build key drops and does
/// not add back, because an `include_str!`, `include_bytes!` or `include!` of such a path would
/// let a changed input ride a green record.
#[test]
fn nothing_the_build_key_drops_is_included_into_the_build() -> Check {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workflow_text = workflow("ci.yml")?;
    let keys = job(&workflow_text, "keys")?;
    let mut stack = vec![root.join("src"), root.join("tests")];
    let mut includes = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(std::ffi::OsStr::to_str) != Some("rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path)?;
            for line in source
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
            {
                for macro_name in ["include_str!(", "include_bytes!(", "include!("] {
                    let Some((_, rest)) = line.split_once(macro_name) else {
                        continue;
                    };
                    includes += 1;
                    let literal = rest.trim_start_matches(|letter: char| letter != '"');
                    let literal = literal
                        .trim_start_matches('"')
                        .split('"')
                        .next()
                        .ok_or("a literal")?;
                    let relative = literal.trim_start_matches("../").trim_start_matches("./");
                    let dropped = relative.ends_with(".md")
                        || ["docs/", "tools/", ".wwfd/", ".keel/", ".github/"]
                            .iter()
                            .any(|prefix| relative.starts_with(prefix));
                    assert!(
                        !dropped || keys.contains(&format!("grep -F $'\\t{relative}'")),
                        "{} includes {relative}, which the build key drops and does not add back: {line}",
                        path.display()
                    );
                }
            }
        }
    }
    assert!(includes > 0, "the scan reads the includes of the tree");
    Ok(())
}

/// Requirement: `simulation` and `e2e/journey` keep their check names, run no test, and end red
/// whenever the `test` job they read did not end success (a skipped required check would
/// otherwise read as a pass), and each reads only its own set of the one report.
#[test]
fn the_report_checks_read_the_one_run_and_fail_closed() -> Check {
    let text = workflow("ci.yml")?;
    for (name, label, class, set) in [
        (
            "simulation",
            "simulation (ubuntu-latest)",
            "simulation",
            "sim_",
        ),
        (
            "e2e-journey",
            "e2e/journey (ubuntu-latest)",
            "e2e/journey",
            "e2e_journey::",
        ),
    ] {
        let body = job(&text, name)?;
        assert!(
            body.contains(&format!(
                "name: {label}\n    needs: [keys, test]\n    if: ${{{{ always() }}}}\n"
            )),
            "{name}: it keeps its check name, waits for the run and runs whatever that run ended"
        );
        assert!(
            body.contains("- if: ${{ needs.test.result != 'success' }}\n        run: |\n          echo \"::error::the test job ended ${{ needs.test.result }}, so there is no report to read\"\n          exit 1\n"),
            "{name}: a test job that did not pass makes this check red"
        );
        assert!(
            body.contains(&format!(
                "suite/debug/larry junit check suite/nextest/ci/junit.xml {class} lgwks_larry::it {set}\n"
            )),
            "{name}: it judges its own set of the one report"
        );
        assert!(
            !body.contains("cargo ")
                && !body.contains("rust-toolchain")
                && !body.contains("checkout"),
            "{name}: it builds and runs nothing"
        );
        assert_eq!(
            body.matches("needs.test.result == 'success' && needs.keys.outputs.test-hit != 'true'")
                .count(),
            2,
            "{name}: the download and the check run only when this run produced a report"
        );
    }
    let test = job(&text, "test")?;
    assert!(
        test.contains(
            "path: |\n            target/nextest/ci/junit.xml\n            target/debug/larry\n"
        ),
        "the test job hands over the report and the binary that reads it"
    );
    assert!(
        !Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".github/workflows/sim.yml")
            .exists(),
        "the simulation and journey checks live in ci.yml, where they can wait for the run"
    );
    Ok(())
}

/// Requirement (larry#945, ADR 0265): the one test that runs cargo's doc tests inside the suite
/// left the `ci` profile's run, where it took 150 s of 217 s (run 48235918), and runs alone after
/// it in the same job, so the report holds every other test and a red proof ends the job red.
/// The two profiles' filters name the same test, one excluding it and one selecting it.
#[test]
fn the_doc_proof_runs_alone_after_the_suite_in_the_same_job() -> Check {
    let text = workflow("ci.yml")?;
    let body = job(&text, "test")?;
    let suite = "run: cargo nextest run --workspace --locked --profile ci\n";
    let proof = "run: cargo nextest run --workspace --locked --profile ci-doc\n";
    let (suite_at, proof_at) = (body.find(suite), body.find(proof));
    assert!(
        matches!((suite_at, proof_at), (Some(before), Some(after)) if before < after),
        "the doc proof runs after the suite, in the test job"
    );
    let config = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".config/nextest.toml"),
    )?;
    assert!(
        config.contains("default-filter = \"not test(cannot_re_tenant_an_intent)\"")
            && config.contains("default-filter = \"test(cannot_re_tenant_an_intent)\""),
        "one profile leaves the doc proof out and the other runs only it"
    );
    Ok(())
}
