//! The package links one integration test binary, never one for each file (larry#945, ADR 0265).
//!
//! Source: the hosted `test` job's cargo timings of 2026-12-08 (122 test targets, 784 CPU seconds,
//! 6 s each on average, `tests/support` compiled again into every binary) and the Cargo Book,
//! "Target auto-discovery" (`autotests = false`) and "Integration tests" (each `tests/*.rs` is its
//! own crate). Requirement: a `tests/<name>.rs` that `tests/it.rs` does not declare is never built,
//! so it never runs; refuse it by name instead of letting it pass unseen, and refuse a second
//! `[[test]]` target, which would link the suite twice.

use std::error::Error;
use std::fs;
use std::path::Path;

/// What every test returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The module names `tests/it.rs` declares, whether plain or behind a `#[path]`.
fn declared(root: &str) -> Vec<String> {
    root.lines()
        .filter_map(|line| line.strip_prefix("mod ")?.strip_suffix(';'))
        .map(str::to_owned)
        .collect()
}

/// The file stem of every top-level `tests/*.rs` but the root itself.
fn top_level(tests: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut stems = Vec::new();
    for entry in fs::read_dir(tests)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or("a test file whose name is not UTF-8")?;
        if stem != "it" {
            stems.push(stem.to_owned());
        }
    }
    stems.sort();
    Ok(stems)
}

/// Every top-level test file is a module of the one binary, and the manifest builds that binary
/// alone: a new `tests/<name>.rs` that nobody declared fails here, naming the file.
#[test]
fn every_top_level_test_file_is_a_module_of_the_one_binary() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tests = root.join("tests");
    let declared = declared(&fs::read_to_string(tests.join("it.rs"))?);
    let orphans: Vec<String> = top_level(&tests)?
        .into_iter()
        .filter(|stem| !declared.contains(stem))
        .collect();
    assert!(
        orphans.is_empty(),
        "tests/it.rs declares no module for these top-level test files, so they are never built: {orphans:?}"
    );
    let manifest = fs::read_to_string(root.join("Cargo.toml"))?;
    assert!(
        manifest
            .lines()
            .any(|line| line.trim() == "autotests = false"),
        "autotests = false keeps cargo from linking one binary for each tests/*.rs"
    );
    assert_eq!(
        manifest.matches("[[test]]").count(),
        1,
        "one [[test]] target builds the whole suite"
    );
    assert!(
        manifest.contains("name = \"it\"\npath = \"tests/it.rs\""),
        "the one test target is `it` at tests/it.rs"
    );
    Ok(())
}

/// The check itself can fail: a root that lacks a declared file is seen as an orphan.
#[test]
fn a_file_the_root_does_not_declare_is_an_orphan() {
    let root = "#[path = \"support/x.rs\"]\nmod x;\nmod alpha;\n";
    assert_eq!(
        declared(root),
        ["x", "alpha"],
        "plain and pathed modules both count"
    );
    assert!(
        !declared(root).contains(&"beta".to_owned()),
        "a file the root never names is not declared"
    );
}
