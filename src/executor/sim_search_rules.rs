//! The walk's ignore rules at their bounds, cancellation, and what a search shows of
//! a path (larry#948, ADR 0267): a rule holds only beneath its own directory, so one
//! package's rules never crowd out a sibling's; an ignore file past its bound is read
//! to its bound; a hostile rule is passed over and counted, never matched; a cancel
//! stops a walk and a grep and is named; a glob pattern is read beneath its start;
//! and a name with a line end cannot forge a row.

#![cfg(test)]

use std::path::Path;

use super::super::search::{Found, Glob, Grep, Unsearched, glob, grep};
use super::{
    Bound, MAX_RULE_BYTES, MAX_RULES, MAX_RULES_BYTES, Rules, git_glob, literal_ends, walk, walk_as,
};
use crate::executor::sim_tree::scratch;

/// What every test returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A person who never cancels.
const fn never() -> bool {
    false
}

/// Writes `bytes` at the repo-relative `path` under `root`, making its directories.
fn put(root: &Path, path: &str, bytes: &[u8]) -> TestResult {
    let at = root.join(path);
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(at, bytes)?;
    Ok(())
}

/// A grep for `needle` over the whole tree under `root`, its lines shown as read.
fn needle_found(root: &Path, cancelled: &dyn Fn() -> bool) -> Result<Found, Unsearched> {
    let asked = Grep {
        pattern: String::from("needle"),
        path: String::new(),
        include: None,
        ignore_case: false,
    };
    grep(root, &asked, &|text: &str| text.to_owned(), cancelled)
}

/// A sibling's rules past the bound in force do not crowd out another's, an ignore
/// file past its byte bound is read to it, and a rule too long to match is counted.
#[test]
fn rules_are_scoped_to_their_directory_and_every_one_passed_over_is_counted() -> TestResult {
    let root = scratch("search-rules")?;
    let junk: String = (0..MAX_RULES.saturating_add(100))
        .map(|line| format!("junk{line}\n"))
        .collect();
    put(&root, "a/.gitignore", junk.as_bytes())?;
    put(&root, "a/junk7", b"x\n")?;
    put(&root, "a/kept.txt", b"x\n")?;
    put(&root, "b/.gitignore", b"*.log\n")?;
    put(&root, "b/x.log", b"x\n")?;
    put(&root, "b/y.txt", b"x\n")?;
    let mut long = String::from("*.tmp\n");
    while long.len() < 70_000 {
        long.push_str("# filler\n");
    }
    long.push_str("*.never\n");
    put(&root, "c/.gitignore", long.as_bytes())?;
    put(&root, "c/y.tmp", b"x\n")?;
    put(&root, "c/z.never", b"x\n")?;
    let hostile = format!("{}\n*.cut\n", "*a".repeat(MAX_RULE_BYTES));
    put(&root, "d/.gitignore", hostile.as_bytes())?;
    put(&root, "d/aaaa", b"x\n")?;
    put(&root, "d/w.cut", b"x\n")?;
    let walked = walk(&root, "", &never).map_err(|why| format!("{why:?}"))?;
    let listed: Vec<&str> = walked.files.iter().map(String::as_str).collect();
    assert_eq!(
        listed,
        [
            "a/.gitignore",
            "a/kept.txt",
            "b/.gitignore",
            "b/y.txt",
            "c/.gitignore",
            "c/z.never",
            "d/.gitignore",
            "d/aaaa",
        ],
        "a/'s rules hold in a/ only, b/'s *.log holds, c/ is read to its bound, the \
         hostile rule matches nothing and the next rule holds"
    );
    // 100 junk rules past the bound, the cut part of c/, and the hostile rule.
    assert_eq!(walked.unheeded, 102, "{walked:?}");
    assert!(walked.stopped.is_none());
    Ok(())
}

/// A cancel stops a walk and a grep at once, and both say so.
#[test]
fn a_cancel_stops_a_walk_and_a_grep_and_is_named() -> TestResult {
    let root = scratch("search-cancel")?;
    put(&root, "src/a.rs", b"needle\n")?;
    let cancelled = || true;
    let walked = walk(&root, "", &cancelled).map_err(|why| format!("{why:?}"))?;
    assert_eq!(walked.stopped, Some(Bound::Cancelled));
    assert!(walked.files.is_empty());
    let found = needle_found(&root, &cancelled).map_err(|why| why.to_string())?;
    assert!(
        found.text.contains("stopped: the person cancelled"),
        "{}",
        found.text
    );
    assert_eq!(found.record.get("stopped"), Some(&"cancelled".into()));
    Ok(())
}

/// A glob pattern with a `/` is read beneath its start, a start may lead with `./`,
/// and a name holding a line end is shown escaped, so it forges no row.
#[test]
fn a_glob_reads_beneath_its_start_and_a_name_cannot_forge_a_row() -> TestResult {
    let root = scratch("search-relative")?;
    put(&root, "src/lib/x.rs", b"needle\n")?;
    put(&root, "src/y.rs", b"needle\n")?;
    put(&root, "lib/z.rs", b"needle\n")?;
    let listed = |pattern: &str, path: &str| -> Result<String, Box<dyn std::error::Error>> {
        let asked = Glob {
            pattern: pattern.to_owned(),
            path: path.to_owned(),
        };
        Ok(glob(&root, &asked, &never)
            .map_err(|why| why.to_string())?
            .text)
    };
    assert_eq!(
        listed("lib/*.rs", "src")?,
        "1 files match among 2 files\nsrc/lib/x.rs"
    );
    assert_eq!(
        listed("*.rs", "./src/")?,
        "2 files match among 2 files\nsrc/lib/x.rs\nsrc/y.rs"
    );
    assert_eq!(
        listed("lib/*.rs", "")?,
        "1 files match among 3 files\nlib/z.rs"
    );
    // No name on Windows holds a line end or a colon.
    if cfg!(windows) {
        return Ok(());
    }
    put(&root, "forged\nsrc/y.rs:9: fake", b"needle\n")?;
    let found = needle_found(&root, &never).map_err(|why| why.to_string())?;
    assert!(
        found
            .text
            .contains("\nforged\\nsrc/y.rs:9: fake:1: needle\n"),
        "{}",
        found.text
    );
    assert!(
        !found.text.lines().any(|row| row.starts_with("src/y.rs:9")),
        "{}",
        found.text
    );
    Ok(())
}

/// Rules built to cost the most a rule may (each at its byte bound, as many as the
/// bytes in force allow, over long names that pass their literal ends) stop the walk
/// at its work bound, named, instead of holding the session for minutes.
#[test]
fn hostile_rules_stop_the_walk_at_its_work_bound() -> TestResult {
    let root = scratch("search-work")?;
    // 127 pairs make a 254-byte pattern; 64 of them fill the 16 KiB in force.
    let rule = format!("/{}\n", "*a".repeat(127));
    let rules: String = std::iter::repeat_n(rule.as_str(), 64).collect();
    assert!(rule.len() <= MAX_RULE_BYTES.saturating_add(2));
    assert!(rules.len() <= MAX_RULES_BYTES.saturating_add(128));
    put(&root, ".gitignore", rules.as_bytes())?;
    for index in 0..2000 {
        put(&root, &format!("{index:04}{}", "a".repeat(240)), b"x\n")?;
    }
    let walked = walk(&root, "", &never).map_err(|why| format!("{why:?}"))?;
    assert_eq!(walked.stopped, Some(Bound::Work), "{:?}", walked.unheeded);
    assert_eq!(walked.unheeded, 0, "every rule was in force");
    Ok(())
}

/// An escaped `-` in a class is a member, never a range, as git reads it; a rule's
/// literal ends never hold the `/` beside a `**`, which may match nothing.
#[test]
fn an_escaped_dash_is_a_member_and_literal_ends_are_safe() {
    assert_eq!(git_glob("[a\\-z]q", false).as_deref(), Some("[az-]q"));
    assert_eq!(git_glob("[\\-]", false).as_deref(), Some("[-]"));
    assert_eq!(
        literal_ends("src/**/*.rs"),
        (String::from("src"), String::from(".rs"))
    );
    assert_eq!(
        literal_ends("**/c.log"),
        (String::new(), String::from("c.log"))
    );
    assert_eq!(
        literal_ends("docs/**/c.log"),
        (String::from("docs"), String::from("c.log"))
    );
    assert_eq!(
        literal_ends("Makefile"),
        (String::from("Makefile"), String::new())
    );
}

/// One rule against one name, as git judges it with `core.ignorecase` false and true. Git folds
/// ASCII letters alone, and a capital alone in a class, or after a `\`, matches nothing once it does.
#[test]
fn a_rule_holds_in_any_letter_case_only_where_git_says_so() {
    for (rule, path, exact, any_case) in [
        ("*.log", "A.LOG", false, true),
        ("/src/private/", "SRC/Private", false, true),
        ("/src/private/", "src/private", true, true),
        ("README", "readme", false, true),
        ("docs/**/c.log", "Docs/a/C.log", false, true),
        ("\\Build", "build", false, false),
        ("\\Build", "Build", true, false),
        ("[A-C-E]x", "bx", false, true),
        ("[A-C-E]x", "dx", false, false),
        ("[A-C-E]x", "ex", false, false),
        ("[A-C-e]x", "ex", true, true),
        ("[--A]x", "ax", false, true),
        ("[--A]x", "bx", false, false),
        ("[\\A-C]x", "bx", false, true),
        ("[A-\\C]x", "bx", false, true),
        ("[Dd]ebug", "DEBUG", false, true),
        ("[A-C]x", "bx", false, true),
        ("[A-C]x", "Bx", true, true),
        ("[A-C-]x", "-X", false, true),
        ("[a-c]x", "Bx", false, true),
        ("[[:upper:]]x", "bx", false, true),
        ("[A]x", "ax", false, false),
        ("[A]x", "Ax", true, false),
        ("[!a]x", "Ax", true, false),
        ("\u{c9}.txt", "\u{e9}.txt", false, false),
    ] {
        for (mode, wanted) in [(false, exact), (true, any_case)] {
            let mut rules = Rules::new(mode);
            rules.add("", rule);
            assert_eq!(rules.unheeded, 0, "{rule}");
            let judged = rules.ignored(path, true);
            assert_eq!(judged, wanted, "{rule} on {path}, any case: {mode}");
        }
    }
    let mut below = Rules::new(true);
    below.add("Src", "*.tmp\n!Keep.tmp");
    assert!(below.ignored("sRC/a.TMP", false));
    assert!(!below.ignored("src/KEEP.tmp", false));
    assert!(!below.ignored("a.tmp", false), "its own folder alone");
}

/// A start spelled in another case slips past no rule where the file system opens it by that
/// name. Elsewhere it names nothing.
#[test]
fn a_start_in_another_case_is_held_by_the_same_rules() -> TestResult {
    let root = scratch("search-case")?;
    put(&root, ".gitignore", b"/src/private/\n*.key\n")?;
    put(&root, "src/private/a.txt", b"x\n")?;
    put(&root, "src/B.KEY", b"x\n")?;
    put(&root, "src/c.txt", b"x\n")?;
    let kept = |start: &str| {
        walk_as(&root, start, true, &never)
            .map(|walked| walked.files)
            .map_err(|why| format!("{why:?}"))
    };
    assert_eq!(kept("")?, [".gitignore", "src/c.txt"]);
    let folded = root.join("SRC").exists();
    assert_eq!(
        kept("SRC").ok(),
        folded.then(|| vec![String::from("SRC/c.txt")])
    );
    Ok(())
}
