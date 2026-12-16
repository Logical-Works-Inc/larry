//! Comment voice: no comment line carries an excuse word or points at the deleted Python checker.
//!
//! Director order 2026-12-02: in-code docs are minimal and say what an item is or does; larry#860.
//! A comment states what the code does today, never what it will do, what it replaced or how it was
//! reached. The scan covers every tracked Rust file under `src/`, `crates/` and `tests/`; matching is
//! case-insensitive over each line whose trimmed text starts with `//`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Phrases refused wherever they appear in a comment line.
const PHRASES: &[&str] = &[
    "placeholder pending",
    "until the real",
    "for now",
    "workaround",
    "phase 2",
    "out of scope",
    "for simplicity",
    "good enough",
    "best effort",
    "best-effort",
    "check_governance.py",
    "python checker",
    "python loader",
    "the python order",
    "python report",
    "as the python",
    "as python did",
    // A deferral the Director's newer order settled (2026-10-26, larry#68).
    "left open by the director",
    // Competitor agents, replaced repositories and process narration (larry#958).
    "claude code",
    "claude-code",
    "gemini-cli",
    "meta-harness",
    "forge-mcp",
    "forge-harness",
    "goose's",
    "the director named",
    "ported from",
];

/// Words refused only as whole words (no letter, digit or underscore on either side).
const WORDS: &[&str] = &[
    "todo",
    "fixme",
    "xxx",
    "hack",
    "mvp",
    "honest",
    "codex",
    "opencode",
    "openhands",
    "agy",
    "antigravity",
    "appcui",
    "codelia",
];

/// The Rust source roots the scan covers.
const ROOTS: &[&str] = &["src/", "crates/", "tests/"];

/// This file names every refused phrase, so it is the one file the scan skips.
const SELF_PATH: &str = "tests/comment_voice.rs";

/// Most refused lines printed in one failure message.
const REPORT_CAP: usize = 200;

/// Most bytes accepted from `git ls-files` (the list of tracked paths).
const LIST_CAP: usize = 4 << 20;

/// Most bytes read from one source file.
const FILE_CAP: u64 = 4 << 20;

/// Whether `word` occurs in `line` with a non-word character (or an edge) on both sides.
fn has_word(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(start, found)| {
        let before = line.get(..start).and_then(|head| head.chars().next_back());
        let after = line
            .get(start.saturating_add(found.len())..)
            .and_then(|tail| tail.chars().next());
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// Whether one comment line carries a refused phrase or word.
fn refused(line: &str) -> bool {
    let lower = line.to_lowercase();
    PHRASES.iter().any(|phrase| lower.contains(phrase))
        || WORDS.iter().any(|word| has_word(&lower, word))
}

/// The tracked `.rs` files under the scanned roots, from `git ls-files` at `root`.
fn tracked_sources(root: &Path) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let out = Command::new("git")
        .args(["ls-files", "-z", "--", "*.rs"])
        .current_dir(root)
        .output()?;
    if !out.status.success() {
        return Err(format!("git ls-files exited with {}", out.status).into());
    }
    if out.stdout.len() > LIST_CAP {
        return Err(format!(
            "git ls-files printed {} bytes, over the {LIST_CAP} cap",
            out.stdout.len()
        )
        .into());
    }
    let text = String::from_utf8(out.stdout)?;
    Ok(text
        .split('\0')
        .filter(|path| ROOTS.iter().any(|prefix| path.starts_with(prefix)) && *path != SELF_PATH)
        .map(PathBuf::from)
        .collect())
}

/// Every refused comment line of `rel` under `root`, as `path:line: text`.
fn offences(root: &Path, rel: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let full = root.join(rel);
    let size = std::fs::metadata(&full)?.len();
    if size > FILE_CAP {
        return Err(format!("{} is {size} bytes, over the {FILE_CAP} cap", rel.display()).into());
    }
    let source = std::fs::read_to_string(&full)?;
    Ok(source
        .lines()
        .enumerate()
        .filter(|&(_, line)| line.trim_start().starts_with("//") && refused(line))
        .map(|(index, line)| {
            format!(
                "{}:{}: {}",
                rel.display(),
                index.saturating_add(1),
                line.trim()
            )
        })
        .collect())
}

#[test]
fn no_comment_carries_an_excuse_or_a_dead_reference() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found: Vec<String> = Vec::new();
    for rel in tracked_sources(root)? {
        found.extend(offences(root, &rel)?);
    }
    let shown: Vec<&str> = found.iter().take(REPORT_CAP).map(String::as_str).collect();
    assert!(
        found.is_empty(),
        "{} comment lines carry an excuse or a dead reference (first {}):\n{}",
        found.len(),
        shown.len(),
        shown.join("\n")
    );
    Ok(())
}

#[test]
fn the_matcher_refuses_each_phrase_and_whole_word_only() {
    assert!(
        refused("// For now this is a placeholder pending the schema"),
        "phrase, mixed case"
    );
    assert!(refused("/// as Python did"), "phrase");
    assert!(refused("//! TODO: wire it"), "whole word");
    assert!(refused("// a best-effort scan"), "hyphenated phrase");
    assert!(
        refused("//! Codex, opencode and gemini-cli check nothing"),
        "competitor agents"
    );
    assert!(
        refused("//! Ported from forge-harness beside Claude Code"),
        "replaced repo and agent"
    );
    assert!(refused("// agy and antigravity notes"), "agent whole word");
    assert!(
        !refused("// a todos list and hackathon notes"),
        "words inside longer words pass"
    );
    assert!(
        !refused("// dishonest is not honestly"),
        "honest inside longer words passes"
    );
    assert!(
        !refused("// strategy and pedagogy stay allowed"),
        "agy inside longer words passes"
    );
    assert!(
        !refused("// CPython `urlsplit` order"),
        "a precise external spec passes"
    );
}
