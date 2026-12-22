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

use crate::rust_files::rust_files;
use crate::workflow_promises::listing;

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
    let mut lost = Vec::new();
    for path in rust_files(vec![tests.clone()])? {
        if path != gates && !built.contains(&fs::canonicalize(&path)?) {
            lost.push(path);
        }
    }
    assert!(
        lost.is_empty(),
        "the compiler never read these test files, so their tests never run; declare each in tests/it.rs: {lost:#?}"
    );
    let stems = top_level(&tests)?;
    let listed = listing(&[])?;
    let quiet = silent(&stems, &listed);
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
