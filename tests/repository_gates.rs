//! The repository's own gates are `cargo nextest` tests, not entry points a consumer runs
//! (Director 2026-12-02, larry#903). This target holds the governance, tracker, mascot and
//! mutation-verdict checks that used to be the subcommands `larry governance`, `larry tracker`,
//! `larry mascot` and `larry mutants verdict`. CI calls these tests, and AGENTS.md's Gates
//! block names the suite that runs them.
//!
//! Source: ADR 0010 (governance checker in Rust), ADR 0014 (the mascot render), ADR 0098 (the
//! mutation lane's one verdict) and GitHub Security Lab, "Keeping your GitHub Actions and
//! workflows secure Part 1" (2021). Requirement: the shipped tree passes each gate, a seeded
//! violation fails it, and the mutation workflow judges a downloaded run through this test.

#[path = "support/temp_dir.rs"]
mod temp_dir;

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use lgwks_larry::mascot::MascotError;
use temp_dir::TempDir;

/// What every test returns.
type Check<T = ()> = Result<T, Box<dyn Error>>;

/// The repository root, the tree the gates judge.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// `name=value` as one argument.
fn word(text: impl Into<OsString>) -> OsString {
    text.into()
}

/// The report a passing run prints on the tree at `tree`, or the error naming every failure.
fn governance(tree: &Path) -> Check {
    let report = lgwks_larry::governance::check(tree);
    if let Some(path) = std::env::var_os("LARRY_GOVERNANCE_REPORT") {
        fs::write(path, report.pretty())?;
    }
    assert!(
        report.ok(),
        "the governance gate failed: {:?}",
        report.errors()
    );
    Ok(())
}

/// Requirement: the shipped documents pass the structural checker (ADR 0010). The report is
/// written where CI asks for it, so the workflow keeps its evidence without a binary.
#[test]
fn the_shipped_tree_passes_the_governance_gate() -> Check {
    governance(root())
}

/// Requirement: a tree with no governed document fails the gate, so the check is a test that
/// can fail (ADR 0010). Adversarial: the missing-document refusal, not a parse crash.
#[test]
fn a_seeded_violation_fails_the_governance_gate() -> Check {
    let tree = TempDir::new()?;
    let report = lgwks_larry::governance::check(&tree);
    assert!(!report.ok(), "an empty tree passes the governance gate");
    assert!(
        report
            .errors()
            .iter()
            .any(|error| error.contains("missing document: INVARIANTS.md")),
        "the refusal names the document: {:?}",
        report.errors()
    );
    Ok(())
}

/// Requirement: `tools/tracker/index.html` equals the render of the tracker data, and a seeded
/// edit makes it stale until the render is written (ADR 0010, ADR 0223).
#[test]
fn the_tracker_page_is_current_after_a_write() -> Check {
    let tree = TempDir::new()?;
    let directory = tree.join("tools/tracker");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("tracker.json"), "{}")?;
    fs::write(directory.join("template.html"), "<p>__TRACKER_DATA__</p>")?;
    assert!(
        !lgwks_larry::governance::tracker::is_current(&tree)?,
        "a page that was never written is stale"
    );
    lgwks_larry::governance::tracker::write(&tree)?;
    assert!(
        lgwks_larry::governance::tracker::is_current(&tree)?,
        "a written page is current"
    );
    fs::write(directory.join("index.html"), "<p>edited by hand</p>")?;
    assert!(
        !lgwks_larry::governance::tracker::is_current(&tree)?,
        "an edited page is stale"
    );
    Ok(())
}

/// Requirement: `docs/larry-mascot.svg` is the render of the one grid, and a seeded file that
/// differs is refused as stale (ADR 0014).
#[test]
fn the_mascot_render_is_current() -> Check {
    lgwks_larry::mascot::run(
        &[
            word("--check"),
            word("--root"),
            root().as_os_str().to_os_string(),
        ],
        &mut Vec::new(),
    )?;
    let tree = TempDir::new()?;
    fs::create_dir(tree.join("docs"))?;
    fs::write(tree.join("docs/larry-mascot.svg"), b"stale\n")?;
    let refused = lgwks_larry::mascot::run(
        &[
            word("--check"),
            word("--root"),
            tree.as_os_str().to_os_string(),
        ],
        &mut Vec::new(),
    );
    assert!(
        matches!(refused, Err(MascotError::Stale)),
        "a seeded render is stale: {refused:?}"
    );
    Ok(())
}

/// The JSON cargo-mutants writes for mutant `index`, as the verdict reads it.
fn mutant(index: usize) -> String {
    let line = index.saturating_add(10);
    let with = if index & 1 == 0 { "true" } else { "false" };
    format!(
        r#"{{"name":"src/m.rs:{line}:5: replace f -> bool with {with}","package":"larry-demo","file":"src/m.rs","function":{{"function_name":"f","return_type":"-> bool","span":{{"start":{{"line":1,"column":1}},"end":{{"line":99,"column":2}}}}}},"span":{{"start":{{"line":{line},"column":5}},"end":{{"line":{line},"column":9}}}},"replacement":"{with}","genre":"FnValue"}}"#
    )
}

/// The settings the lane publishes, read from the workflow that judges a pull request.
fn lane_settings() -> Check<String> {
    Ok(fs::read_to_string(
        root().join(".github/workflows/mutants.yml"),
    )?)
}

/// A valid judged run under `tree`: two mutants, each caught on both architectures, with
/// the plan, diff, outcomes and job list the lane uploads.
fn honest_run(tree: &Path, settings: &str) -> Check<PathBuf> {
    let artifacts = tree.join("artifacts");
    fs::create_dir_all(artifacts.join("mutants-plan"))?;
    let mutants: Vec<String> = (0..2).map(mutant).collect();
    fs::write(
        artifacts.join("mutants-plan/list.json"),
        format!("[{}]", mutants.join(",")),
    )?;
    fs::create_dir_all(artifacts.join("mutants-diff"))?;
    fs::write(
        artifacts.join("mutants-diff/pr.diff"),
        "diff --git a/src/m.rs b/src/m.rs\n",
    )?;
    for arch in ["x86_64", "aarch64"] {
        let folder = artifacts.join(format!("mutants-outcomes-{arch}-0"));
        fs::create_dir_all(&folder)?;
        let outcomes: Vec<String> = mutants
            .iter()
            .map(|mutant| {
                format!(
                    r#"{{"scenario":{{"Mutant":{mutant}}},"summary":"CaughtMutant","log_path":"log/m.log"}}"#
                )
            })
            .collect();
        fs::write(
            folder.join("outcomes.json"),
            format!(
                r#"{{"cargo_mutants_version":"27.1.0","outcomes":[{{"scenario":"Baseline","summary":"Success"}},{}],"total_mutants":2}}"#,
                outcomes.join(",")
            ),
        )?;
    }
    fs::write(
        tree.join("jobs.json"),
        r#"[{"name":"plan","conclusion":"success"},{"name":"warm-aarch64","conclusion":"skipped"},{"name":"shard x86_64 0/1","conclusion":"success"},{"name":"shard aarch64 0/1","conclusion":"success"}]"#,
    )?;
    let settings_path = tree.join("settings.yml");
    fs::write(&settings_path, settings)?;
    Ok(settings_path)
}

/// The four arguments `larry mutants verdict` took, as the library reads them.
fn verdict_args(settings: &Path, tree: &Path) -> [OsString; 4] {
    [
        word("verdict"),
        settings.as_os_str().to_os_string(),
        tree.join("artifacts").into_os_string(),
        tree.join("jobs.json").into_os_string(),
    ]
}

/// Requirement: the mutation lane's verdict passes a run whose every mutant is caught on both
/// architectures, and fails closed when an outcomes artifact is missing (ADR 0098). The test
/// replaces the `larry mutants verdict` entry point the Director removed (larry#903).
#[test]
fn the_mutants_verdict_judges_an_honest_run() -> Check {
    let tree = TempDir::new()?;
    let settings = honest_run(&tree, &lane_settings()?)?;
    let mut out = Vec::new();
    assert!(
        lgwks_larry::mutants::run(&verdict_args(&settings, &tree), &mut out)?,
        "an honest run passes: {}",
        String::from_utf8_lossy(&out)
    );
    fs::remove_file(tree.join("artifacts/mutants-outcomes-x86_64-0/outcomes.json"))?;
    let mut refused = Vec::new();
    let error = lgwks_larry::mutants::run(&verdict_args(&settings, &tree), &mut refused)
        .err()
        .ok_or("a missing outcomes artifact was judged")?;
    assert!(
        error.to_string().contains("mutants-outcomes-x86_64-0")
            || error.to_string().contains("outcomes artifacts for"),
        "the refusal names the damaged outcome: {error}"
    );
    Ok(())
}

/// The mutation workflow calls this test with the judged run's downloaded artifacts and job
/// list in `LARRY_MUTANTS_SETTINGS`, `LARRY_MUTANTS_ARTIFACTS` and `LARRY_MUTANTS_JOBS`, and
/// writes the report to `LARRY_MUTANTS_LOG`. Without them it runs a local fixture, so the test
/// always runs and a developer can drive it by hand.
#[test]
fn the_workflow_judges_the_downloaded_run() -> Check {
    let named = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let tree = TempDir::new()?;
    let (settings, artifacts, jobs) = match (
        named("LARRY_MUTANTS_SETTINGS"),
        named("LARRY_MUTANTS_ARTIFACTS"),
        named("LARRY_MUTANTS_JOBS"),
    ) {
        (Some(settings), Some(artifacts), Some(jobs)) => (settings, artifacts, jobs),
        _ => {
            let settings = honest_run(&tree, &lane_settings()?)?;
            (settings, tree.join("artifacts"), tree.join("jobs.json"))
        }
    };
    let args = [
        word("verdict"),
        settings.into_os_string(),
        artifacts.into_os_string(),
        jobs.into_os_string(),
    ];
    let mut out = Vec::new();
    let judged = lgwks_larry::mutants::run(&args, &mut out);
    if let Some(log) = std::env::var_os("LARRY_MUTANTS_LOG") {
        fs::write(log, &out)?;
    }
    let passed = judged?;
    assert!(
        passed,
        "the workflow's judged run fails: {}",
        String::from_utf8_lossy(&out)
    );
    Ok(())
}

/// The library refuses a command line that is not `verdict <settings> <artifacts> <jobs.json>`,
/// so the removed subcommand's argument check still holds (ADR 0098).
#[test]
fn the_mutants_verdict_refuses_a_wrong_command_line() -> Check {
    let error = lgwks_larry::mutants::run(&[word("verdict")], &mut Vec::new())
        .err()
        .ok_or("a short command line was judged")?;
    assert!(
        error.to_string().contains("usage: larry mutants verdict"),
        "the refusal names the form: {error}"
    );
    Ok(())
}
