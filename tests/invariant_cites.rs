//! Each test an invariant names as its proof is a test in the tree (larry#871). An invariant is
//! one line holding the rule, why and the test that enforces it (`~/.codex/AGENTS.md`); a test
//! renamed or deleted leaves the rule citing a proof that no longer runs, and the next agent
//! trusts it. Source: the split of INVARIANTS.md into parts, where every rule was re-read.

use std::error::Error;
use std::fs;
use std::path::Path;

#[path = "support/governed_whole.rs"]
mod governed_whole;
#[path = "support/rust_files.rs"]
mod rust_files;

/// The name openings a test of this repository takes; another backticked name is an item.
const TEST_OPENINGS: [&str; 7] = ["sim_", "a_", "an_", "the_", "every_", "no_", "each_"];

/// The last path segment of each backticked token in `text` that reads as a test name: a known
/// opening and at least three words, so a variable (`no_proxy`) or a short module is left out.
fn cited_tests(text: &str) -> Vec<String> {
    let mut names: Vec<String> = text
        .split('`')
        .skip(1)
        .step_by(2)
        .filter_map(|token| token.rsplit("::").next())
        .filter(|name| {
            TEST_OPENINGS
                .iter()
                .any(|opening| name.starts_with(opening))
                && name.matches('_').count() >= 2
                && name
                    .bytes()
                    .all(|byte| byte == b'_' || byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
        .map(String::from)
        .collect();
    names.sort();
    names.dedup();
    names
}

#[test]
fn every_test_an_invariant_cites_is_a_test_in_the_tree() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let invariants = governed_whole::whole(root, "INVARIANTS.md", "docs/invariants")?;
    let cited = cited_tests(&invariants);
    assert!(
        cited.len() > 100,
        "the invariants cite their tests: {}",
        cited.len()
    );
    let mut defined = String::new();
    let roots = vec![root.join("src"), root.join("crates"), root.join("tests")];
    for source in rust_files::rust_files(roots)? {
        defined.push_str(&fs::read_to_string(source)?);
    }
    let missing: Vec<&String> = cited
        .iter()
        .filter(|name| {
            !defined.contains(&format!("fn {name}(")) && !defined.contains(&format!("mod {name};"))
        })
        .collect();
    assert!(
        missing.is_empty(),
        "the invariants cite tests no source defines: {missing:?}"
    );
    Ok(())
}

#[test]
fn the_cite_reader_takes_test_names_and_leaves_items() {
    let text = "Test: `executor::sim::sim_a_kill` and `the_rule_holds`; `MAX_WIDTH`, \
        `larry governance`, `a_b::C`, `sim_a_kill`, `no_proxy`, `executor::sim_steps`.";
    assert_eq!(cited_tests(text), ["sim_a_kill", "the_rule_holds"]);
}
