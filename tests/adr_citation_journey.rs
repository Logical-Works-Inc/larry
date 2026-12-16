//! Every decision record a workflow, a manifest, a rule file, a codebook row or a source comment
//! cites is a record that exists. A reader who follows "ADR NNNN" from a workflow to find why a
//! gate runs the way it does lands on nothing, and the claim "this is decided" has no decision
//! behind it.
//!
//! Source: AGENTS.md ("every claim names its test, gate or CI lane") and `tests/adr_numbers.rs`,
//! which keeps each number to one file but never checks that a cited number has a file.
//! Requirement proved: a citation names a number that `docs/adr` holds.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

/// What every test returns.
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// Where the citations are read: the places a person looks for the reason of a rule.
const PLACES: [&str; 12] = [
    ".github",
    "AGENTS.md",
    "GOVERNANCE.md",
    "README.md",
    "CODEBOOK.md",
    "INVARIANTS.md",
    "Cargo.toml",
    "docs/codebook",
    "docs/invariants",
    "docs/product",
    "src",
    "tests",
];

/// The repository root.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// Every text file under `at` that can carry a citation.
fn texts(at: &Path, found: &mut Vec<PathBuf>) -> TestResult {
    if at.is_file() {
        found.push(at.to_path_buf());
        return Ok(());
    }
    for entry in fs::read_dir(at)? {
        let path = entry?.path();
        if path.is_dir() {
            texts(&path, found)?;
        } else if matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("md" | "rs" | "yml" | "toml")
        ) {
            found.push(path);
        }
    }
    Ok(())
}

/// The four-digit numbers that follow "ADR " in `text`.
fn cited(text: &str) -> Vec<String> {
    text.split("ADR ")
        .skip(1)
        .map(|rest| rest.chars().take(4).collect::<String>())
        .filter(|number| number.len() == 4 && number.bytes().all(|byte| byte.is_ascii_digit()))
        .collect()
}

/// The numbers `docs/adr` holds a file for.
fn held() -> TestResult<BTreeSet<String>> {
    let mut numbers = BTreeSet::new();
    for entry in fs::read_dir(root().join("docs/adr"))? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        numbers.insert(name.chars().take(4).collect());
    }
    Ok(numbers)
}

/// A person follows each "ADR NNNN" of the places a rule is explained: every number has a record.
/// Bug caught: a workflow comment cites the decision that was meant to be written (the next free
/// number at the time) and the number was never taken, so the reason for a fail-closed gate is a
/// dead reference (larry#903).
#[test]
fn every_cited_decision_record_exists() -> TestResult {
    let held = held()?;
    assert!(held.contains("0260"), "the decision records were read");
    let mut files = Vec::new();
    for place in PLACES {
        texts(&root().join(place), &mut files)?;
    }
    assert!(
        files.len() > 100,
        "the walk found the files: {}",
        files.len()
    );
    let mut dangling = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file)?;
        for number in cited(&text) {
            if !held.contains(&number) {
                let place = file.strip_prefix(root())?.display();
                dangling.push(format!("{place}: ADR {number}"));
            }
        }
    }
    dangling.sort_unstable();
    dangling.dedup();
    assert!(
        dangling.is_empty(),
        "citations with no record:\n{}",
        dangling.join("\n")
    );
    Ok(())
}
