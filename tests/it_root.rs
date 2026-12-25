//! The package links one integration test binary, and every test file is compiled into it
//! (larry#1054).
//!
//! Source: the hosted `test` job's cargo timings of 2026-12-08 (122 test targets, 6 s each on
//! average), the Cargo Book, "Target auto-discovery" (`autotests = false` drops every target the
//! manifest does not name) and rustc's `--emit=dep-info` (one `path:` line for each file read).
//! Requirement: a test file in no `mod` tree, or under a `cfg` that is off, is never built and
//! never runs; the compiler's own record names it, whatever its source text says.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lgwks_std::json::{self, Value};

use crate::gate_reader::listing;
use crate::rng::Rng;
use crate::rust_files::rust_files;
use crate::windows_gates;
use crate::workflow_promises::{job_lines, read};

/// What every test returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The targets the manifest builds: the suite, and the gates the governance job runs alone.
const TARGETS: [&str; 2] = ["it", "repository_gates"];

/// The files a dep-info text says the compiler read, as it spells them. Make syntax: a rule with
/// no prerequisites is `path:`, and a space in a path is escaped.
fn compiled(dep_info: &str) -> Vec<PathBuf> {
    dep_info
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.strip_suffix(':'))
        .map(|path| PathBuf::from(path.replace("\\ ", " ")))
        .collect()
}

/// The top-level test files, by stem, whose module lists no test in this binary.
fn silent<'stem>(stems: &'stem [String], listed: &[String]) -> Vec<&'stem str> {
    let modules: BTreeSet<&str> = listed
        .iter()
        .filter_map(|path| path.split_once("::").map(|(module, _)| module))
        .collect();
    stems
        .iter()
        .map(String::as_str)
        .filter(|stem| !modules.contains(stem))
        .collect()
}

/// The stem of every top-level `tests/*.rs` but the targets themselves.
fn top_level(tests: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut stems = Vec::new();
    for entry in fs::read_dir(tests)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or("a test file whose name is not UTF-8")?;
        if !TARGETS.contains(&stem) {
            stems.push(stem.to_owned());
        }
    }
    stems.sort();
    Ok(stems)
}

/// Every `.rs` file under `tests/` is one the compiler read to build this binary, and every
/// top-level one lists a test here: an undeclared file, a deleted `mod` line and a `cfg` that
/// switches a module off each fail, naming the file.
#[test]
fn every_test_file_is_compiled_into_the_one_binary() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tests = root.join("tests");
    let record = std::env::current_exe()?.with_extension("d");
    let text = fs::read_to_string(&record)
        .map_err(|error| format!("no dep-info at {}: {error}", record.display()))?;
    let mut built = BTreeSet::new();
    for path in compiled(&text) {
        built.insert(fs::canonicalize(root.join(path))?);
    }
    let gates = tests.join("repository_gates.rs");
    // What only a listed gate keeps from Windows is not compiled there, and is tested elsewhere.
    let gated = windows_gates::kept_from_here()?;
    let mut lost = Vec::new();
    for path in rust_files(vec![tests.clone()])? {
        if path != gates
            && !built.contains(&fs::canonicalize(&path)?)
            && !gated.files.contains(&fs::canonicalize(&path)?)
        {
            lost.push(path);
        }
    }
    assert!(
        lost.is_empty(),
        "the compiler never read these test files, so their tests never run; declare each in tests/it.rs: {lost:#?}"
    );
    let stems = top_level(&tests)?;
    let listed = listing(&[])?;
    let quiet: Vec<&str> = silent(&stems, &listed)
        .into_iter()
        .filter(|stem| !gated.holds(stem))
        .collect();
    assert!(
        quiet.is_empty(),
        "these top-level test files list no test in the one binary: {quiet:?}"
    );
    assert_eq!(
        listing(&["--ignored"])?,
        Vec::<String>::new(),
        "an ignored test never runs in CI; AGENTS.md forbids #[ignore]"
    );
    Ok(())
}

/// The manifest builds the suite and the gates, and nothing else.
#[test]
fn the_manifest_builds_exactly_the_two_test_targets() -> TestResult {
    let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))?;
    assert!(
        manifest
            .lines()
            .any(|line| line.trim() == "autotests = false"),
        "autotests = false keeps cargo from linking one binary for each tests/*.rs"
    );
    assert_eq!(
        manifest.matches("[[test]]").count(),
        TARGETS.len(),
        "the manifest builds exactly these test targets: {TARGETS:?}"
    );
    for target in TARGETS {
        assert!(
            manifest.contains(&format!(
                "name = \"{target}\"\npath = \"tests/{target}.rs\""
            )),
            "the test target `{target}` is at tests/{target}.rs"
        );
    }
    Ok(())
}

/// The flags that make nextest build and run one target cargo reports, `--test it` for the suite.
fn selector(target: &Value) -> Result<String, Box<dyn Error>> {
    let name = target
        .get("name")
        .and_then(Value::as_str)
        .ok_or("no name")?;
    let kind = target
        .get("kind")
        .and_then(|kinds| kinds.get(0))
        .and_then(Value::as_str)
        .ok_or("no kind")?;
    match kind {
        "lib" => Ok("--lib".to_owned()),
        "bin" => Ok("--bins".to_owned()),
        "test" => Ok(format!("--test {name}")),
        other => Err(format!("no runner is known for the {other} target {name}").into()),
    }
}

/// The flags of a `targets:` value, each `--test` joined to the name after it.
fn flags(targets: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in targets.split_whitespace() {
        match found.last_mut().filter(|last| *last == "--test") {
            Some(last) => {
                last.push(' ');
                last.push_str(word);
            }
            None => found.push(word.to_owned()),
        }
    }
    found
}

/// The `test` job's two runners split the suite by target (larry#1059). A target neither names is
/// never built and its tests never run, on a green check; one both name is paid for twice. Cargo
/// says which targets exist, so a new one fails here until a runner takes it.
#[test]
fn the_two_runners_run_every_target_exactly_once() -> TestResult {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--no-deps", "--locked", "--format-version", "1"])
        .arg("--manifest-path")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let metadata: Value = json::from_slice(&output.stdout)?;
    let mut owed = BTreeSet::new();
    for package in metadata
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("cargo lists no packages")?
    {
        for target in package
            .get("targets")
            .and_then(Value::as_array)
            .ok_or("a package lists no targets")?
        {
            owed.insert(selector(target)?);
        }
    }
    let job = job_lines(&read(".github/workflows/ci.yml")?, "test");
    let mut run: Vec<String> = job
        .iter()
        .filter_map(|line| line.trim().strip_prefix("- {part: "))
        .filter_map(|leg| leg.strip_suffix('}')?.split_once(", targets: "))
        .flat_map(|(_, targets)| flags(targets))
        .collect();
    run.sort();
    assert_eq!(
        run,
        owed.into_iter().collect::<Vec<String>>(),
        "the runners of `test` together select each of cargo's targets once"
    );
    assert!(
        job.iter().any(|line| line.trim() == "fail-fast: false"),
        "a failure on one runner never hides what the other would have found"
    );
    Ok(())
}

/// Marks a child this module started, so a child never starts one of its own.
const SLICE_CHILD: &str = "LARRY_ONE_BINARY_SLICE_CHILD";

/// The files that failed as threads of one process (larry#1057): the six that restart a journal
/// under its file lock, and the three that start `larry` children beside them.
const SLICE: [&str; 10] = [
    "sim_answered_restore::",
    "sim_journal_bytes::",
    "sim_keyed_journal::",
    "sim_crash_restore::",
    "sim_forged_restore::",
    "sim_chaos_restart::",
    "e30_questions::",
    "sim_serve::",
    "sim_serve_hostile::",
    "sim_mcp_stdio::",
];

/// Under `cargo test` the suite is threads of one process, and a neighbour's fork held the lock
/// of a journal another test had just closed: some of this slice was refused `Durable(Locked)` in
/// every round. A round costs about nine seconds of four cores, so there are two, at once, of a seeded
/// width.
#[test]
fn sim_the_journal_sims_and_the_server_sims_pass_as_threads_of_one_process() -> TestResult {
    if std::env::var_os(SLICE_CHILD).is_some() {
        return Ok(());
    }
    let gated = windows_gates::kept_from_here()?;
    let listed = listing(&[])?;
    // A gate may keep a whole file from Windows; one that keeps a part leaves the rest to run.
    let slice: Vec<&str> = SLICE
        .into_iter()
        .filter(|file| {
            listed.iter().any(|test| test.starts_with(file))
                || !gated.holds(file.trim_end_matches(':'))
        })
        .collect();
    // Both rounds at once: a round waits on its flushes far longer than on a core.
    let exe = std::env::current_exe()?;
    let rounds = std::thread::scope(|scope| {
        let mut started = Vec::new();
        for seed in 0..2_u64 {
            let threads = Rng(seed).below(5).saturating_add(4);
            let mut round = Command::new(&exe);
            round
                .env(SLICE_CHILD, "1")
                .arg(format!("--test-threads={threads}"))
                .args(&slice);
            started.push(scope.spawn(move || (seed, threads, round.output())));
        }
        started
            .into_iter()
            .map(|round| round.join().map_err(|_panicked| "a round panicked"))
            .collect::<Result<Vec<_>, _>>()
    })?;
    let mut failing = Vec::new();
    for (seed, threads, output) in rounds {
        let output = output?;
        let text = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            let said: Vec<&str> = text
                .lines()
                .filter(|line| line.starts_with("    ") || line.starts_with("Error: "))
                .collect();
            failing.push(format!("seed {seed}, {threads} threads: {said:#?}"));
        }
        let ran = |file: &&str| {
            text.lines()
                .any(|line| line.starts_with(&format!("test {file}")))
        };
        assert!(
            slice.iter().all(ran),
            "a file of the slice ran no test: {text}"
        );
    }
    assert!(
        failing.is_empty(),
        "tests that pass one process each fail as threads of one process: {failing:#?}"
    );
    Ok(())
}

/// The readers can fail: only a file with its own rule was compiled, a prerequisite or an
/// environment line is none, and a module that lists no test is named even beside one whose name
/// it begins.
#[test]
fn a_file_the_compiler_never_read_and_a_module_with_no_test_are_seen() {
    let record = "/t/it-1f.d: tests/it.rs tests/alpha.rs\n\ntests/it.rs:\ntests/a\\ b.rs:\n\
                  # env-dep:CARGO_MANIFEST_DIR=/x:\n";
    assert_eq!(
        compiled(record),
        [PathBuf::from("tests/it.rs"), PathBuf::from("tests/a b.rs")]
    );
    let stems = ["alpha".to_owned(), "beta".to_owned()];
    let listed = ["alpha::one".to_owned(), "beta_two::one".to_owned()];
    assert_eq!(silent(&stems, &listed), ["beta"]);
}
