//! Seeded simulations of a session's ranged read and search (larry#948, ADR 0267).
//!
//! - Every window of a generated file reads back its lines, numbered, under the byte
//!   bound, and the next offsets each heading names tile the file with no gap or overlap.
//! - The files a walk keeps are exactly the files `git ls-files --others
//!   --exclude-standard` lists for the same generated tree and `.gitignore` files,
//!   less symlinks: git is the oracle for ignore semantics, not a second copy of
//!   this code.
//! - Grep and glob over that tree equal a brute-force answer and are byte-identical
//!   run to run. Nothing through a symlink or inside `.git` is ever shown.
//! - A catastrophic regex returns, an oversized one is refused by type, and a secret
//!   the redactor knows is neither shown nor matchable.
//!
//! Sources: CWE-59 (a link out of the tree), CWE-770 (every bound holds), CWE-1333
//! (ReDoS), gitignore(5), and the failures other agents' searches showed 2026-12-12
//! (unsorted results, a truncation flag that fires at exactly the cap, dotfile secrets).

use std::path::Path;
use std::process::Command;

use lgwks_std::seeded::Seeded;

use super::{
    Glob, Grep, LINE_BYTES, MAX_SHOWN_MATCHES, READ_LINES, READ_WINDOW_BYTES, Span, Unsearched,
    glob, grep, window,
};
use crate::executor::redact::Redactor;
use crate::executor::search_walk::{Unwalkable, walk, walk_as};
use crate::executor::sim_tree::scratch;
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds each generated simulation runs.
const SEEDS: u64 = 64;

/// A person who never cancels.
const fn never() -> bool {
    false
}

/// The words a generated line is built from; none is a regex metacharacter.
const WORDS: [&str; 8] = [
    "alpha", "beta", "gamma", "delta", "omega", "sigma", "theta", "kappa",
];

/// Directory names a generated tree draws from.
const DIRS: [&str; 7] = [
    "src",
    "build",
    "docs",
    "node_modules",
    "lib",
    "Build",
    "DOCS",
];

/// File names a generated tree draws from.
const FILES: [&str; 15] = [
    "a.rs",
    "b.txt",
    "c.log",
    "keep.log",
    "Main.RS",
    "notes.md",
    "x.tmp",
    "é.txt",
    "v.1",
    "x[1].txt",
    "d.pyc",
    "C.LOG",
    "Bx",
    "qx",
    "\u{c9}.txt",
];

/// `.gitignore` lines a generated tree draws from: by name, by extension, a directory
/// only, anchored, a negation, a double star, everything beneath a directory with a
/// file re-included, a `**` inside a name, a POSIX class, escaped brackets and capitals in and
/// out of a class.
const RULES: [&str; 21] = [
    "*.log",
    "!keep.log",
    "build/",
    "/b.txt",
    "*.tmp",
    "docs/**/c.log",
    "node_modules",
    "# a comment",
    "lib/**",
    "!lib/keep.log",
    "src/**",
    "!src/a.rs",
    "**.pyc",
    "*.[[:digit:]]",
    "x\\[1\\].txt",
    "[A-C]x",
    "[Q]x",
    "[[:upper:]]x",
    "/Src/A.rs",
    "main.rs",
    "\u{e9}.txt",
];

/// A generated line of one to six words.
fn line(rng: &mut Seeded) -> Result<String, SimError> {
    let count = rng.below(6)?.saturating_add(1);
    let mut words = Vec::new();
    for _ in 0..count {
        words.push(
            *WORDS
                .get(rng.index(WORDS.len())?)
                .ok_or(SimError::Missing("word"))?,
        );
    }
    Ok(words.join(" "))
}

/// A generated text of `lines` lines, some long and some not ASCII.
fn text(rng: &mut Seeded, lines: usize) -> Result<String, SimError> {
    let mut out = String::new();
    for _ in 0..lines {
        match rng.below(20)? {
            0 => out.push_str(&"é".repeat(LINE_BYTES)),
            1 => {}
            _ => out.push_str(&line(rng)?),
        }
        out.push('\n');
    }
    Ok(out)
}

/// For every seed, the windows a read walks by the next offsets each heading names
/// tile the file: every line once, in order, numbered, under the byte bound.
#[test]
fn sim_read_windows_tile_the_file_by_their_next_offsets() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let count = usize::try_from(rng.below(5000)?)?;
        let body = text(&mut rng, count)?;
        let limit = usize::try_from(rng.below(3000)?)?.saturating_add(1);
        let expected: Vec<&str> = body.lines().collect();
        let mut offset: i64 = 1;
        let mut seen = 0_usize;
        loop {
            let shown =
                window(&body, Span { offset, limit }).map_err(|total| format!("past {total}"))?;
            assert!(
                shown.text.len() <= READ_WINDOW_BYTES,
                "seed {seed}: the byte bound"
            );
            assert_eq!(shown.total, expected.len(), "seed {seed}: the total");
            for row in shown.text.lines() {
                let (number, kept) = row.split_once('\t').ok_or("a numbered row")?;
                seen = seen.saturating_add(1);
                assert_eq!(
                    number.trim().parse::<usize>()?,
                    seen,
                    "seed {seed}: numbered in order"
                );
                let whole = *expected.get(seen.saturating_sub(1)).ok_or("a line")?;
                if whole.len() > LINE_BYTES {
                    let cut = format!(" [line cut: {} bytes]", whole.len());
                    let kept = kept.strip_suffix(&cut).ok_or("a cut line is marked")?;
                    assert!(
                        whole.starts_with(kept) && kept.len() <= LINE_BYTES,
                        "seed {seed}: a cut prefix"
                    );
                } else {
                    assert_eq!(kept, whole, "seed {seed}: line {seen} whole");
                }
            }
            assert!(
                shown.last.saturating_sub(shown.first) < limit.min(READ_LINES),
                "seed {seed}: the line limit"
            );
            let heading = shown.heading();
            match heading.split_once("read with offset ") {
                Some((_, next)) => offset = next.parse()?,
                None => break,
            }
        }
        assert_eq!(seen, expected.len(), "seed {seed}: every line, once");
    }
    Ok(())
}

/// A negative offset reads the file's last lines; an offset past the end names the
/// line count; an empty file says so.
#[test]
fn a_read_window_from_the_end_past_the_end_and_of_nothing() -> TestResult {
    let body = "one\ntwo\nthree\n";
    let tail = window(
        body,
        Span {
            offset: -2,
            limit: 10,
        },
    )
    .map_err(|total| format!("{total}"))?;
    assert_eq!(tail.text, "     2\ttwo\n     3\tthree\n");
    assert_eq!(tail.heading(), "lines 2-3 of 3");
    let all = window(
        body,
        Span {
            offset: -99,
            limit: 10,
        },
    )
    .map_err(|total| format!("{total}"))?;
    assert_eq!(all.first, 1, "a tail longer than the file is the file");
    assert_eq!(
        window(
            body,
            Span {
                offset: 4,
                limit: 10
            }
        ),
        Err(3)
    );
    let empty = window("", Span::WHOLE).map_err(|total| format!("{total}"))?;
    assert_eq!(empty.heading(), "the file is empty");
    assert_eq!(
        window(
            "",
            Span {
                offset: 2,
                limit: 1
            }
        ),
        Err(0)
    );
    let first = window(
        body,
        Span {
            offset: 1,
            limit: 1,
        },
    )
    .map_err(|total| format!("{total}"))?;
    assert_eq!(first.heading(), "lines 1-1 of 3; more: read with offset 2");
    Ok(())
}

/// Writes `bytes` at the repo-relative `path` under `root`, making its directories.
fn put(root: &Path, path: &str, bytes: &[u8]) -> Result<(), SimError> {
    let at = root.join(path);
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(at, bytes)?;
    Ok(())
}

/// A generated tree under `root`, made a git repository with no commit so git can
/// judge it: files in nested directories, `.gitignore` files at the root and below,
/// symlinks to a file, to a directory and out of the tree, and files inside `.git`.
fn tree(root: &Path, rng: &mut Seeded) -> Result<(), SimError> {
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(crate::os_names::plain_path(root))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()?;
    assert!(git.success(), "git init");
    put(root, ".git/needle.txt", b"alpha inside git\n")?;
    let files = rng.below(30)?.saturating_add(5);
    for _ in 0..files {
        let depth = rng.below(4)?;
        let mut path = String::new();
        for _ in 0..depth {
            path.push_str(
                DIRS.get(rng.index(DIRS.len())?)
                    .ok_or(SimError::Missing("dir"))?,
            );
            path.push('/');
        }
        path.push_str(
            FILES
                .get(rng.index(FILES.len())?)
                .ok_or(SimError::Missing("file"))?,
        );
        let lines = usize::try_from(rng.below(40)?)?;
        put(root, &path, text(rng, lines)?.as_bytes())?;
    }
    for base in ["", "src/", "docs/"] {
        if rng.below(2)? == 0 {
            continue;
        }
        let mut rules = String::new();
        for _ in 0..rng.below(4)?.saturating_add(1) {
            rules.push_str(
                RULES
                    .get(rng.index(RULES.len())?)
                    .ok_or(SimError::Missing("rule"))?,
            );
            rules.push('\n');
        }
        put(root, &format!("{base}.gitignore"), rules.as_bytes())?;
    }
    if rng.below(2)? == 0 {
        put(root, ".git/info/exclude", b"notes.md\n")?;
    }
    put(root, "bin.dat", b"alpha\0binary")?;
    {
        use crate::os_names::symlink;
        symlink("bin.dat", root.join("link.txt"))?;
        symlink("/", root.join("escape"))?;
        if root.join("src").is_dir() {
            symlink("../src", root.join("src-link"))?;
        }
    }
    Ok(())
}

/// The files git lists as untracked and not ignored in `root`, less symlinks, sorted: with the
/// `core.ignorecase` `git init` set there, or with `any_case` instead.
fn git_oracle(root: &Path, any_case: Option<bool>) -> Result<Vec<String>, SimError> {
    let folds = any_case.map(|folds| format!("core.ignorecase={folds}"));
    let out = Command::new("git")
        .args(folds.iter().flat_map(|folds| ["-c", folds]))
        .args([
            "-c",
            "core.excludesFile=/dev/null",
            "-c",
            "core.quotePath=false",
        ])
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .current_dir(crate::os_names::plain_path(root))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()?;
    assert!(out.status.success(), "git ls-files");
    let mut files = Vec::new();
    for name in String::from_utf8(out.stdout)?
        .split('\0')
        .filter(|name| !name.is_empty())
    {
        if !std::fs::symlink_metadata(root.join(name))?
            .file_type()
            .is_symlink()
        {
            files.push(name.to_owned());
        }
    }
    files.sort();
    Ok(files)
}

/// For every seed, the walk keeps exactly the files git would, never a path through
/// a symlink or inside `.git`, and counts the links it passed.
#[test]
fn sim_the_walk_keeps_what_git_keeps_and_follows_no_link() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed.wrapping_add(1 << 20));
        let root = scratch("search-walk")?;
        tree(&root, &mut rng)?;
        let walked = walk(&root, "", &never).map_err(|why| format!("{why:?}"))?;
        assert_eq!(
            walked.files,
            git_oracle(&root, None)?,
            "seed {seed}: the files git keeps"
        );
        for any_case in [false, true] {
            let walked = walk_as(&root, "", any_case, &never).map_err(|why| format!("{why:?}"))?;
            assert_eq!(
                walked.files,
                git_oracle(&root, Some(any_case))?,
                "seed {seed}: the files git keeps, any case: {any_case}"
            );
        }
        assert!(
            walked.links >= 2,
            "seed {seed}: the links are counted: {}",
            walked.links
        );
        assert!(
            walked.stopped.is_none(),
            "seed {seed}: nothing stopped the walk"
        );
        for path in &walked.files {
            assert!(
                !path.starts_with(".git/") && !path.starts_with("escape"),
                "seed {seed}: {path}"
            );
        }
    }
    Ok(())
}

/// For every seed, a grep for a word equals the brute-force answer over the files the
/// walk keeps, a glob by extension equals its filter, and a second run is
/// byte-identical.
#[test]
fn sim_grep_and_glob_equal_brute_force_and_replay_byte_for_byte() -> TestResult {
    let keep = |text: &str| text.to_owned();
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed.wrapping_add(2 << 20));
        let root = scratch("search-grep")?;
        tree(&root, &mut rng)?;
        let word = *WORDS
            .get(rng.index(WORDS.len())?)
            .ok_or(SimError::Missing("word"))?;
        let asked = Grep {
            pattern: word.to_owned(),
            path: String::new(),
            include: None,
            ignore_case: false,
        };
        let found = grep(&root, &asked, &keep, &never).map_err(|why| why.to_string())?;
        let mut expected = Vec::new();
        for path in git_oracle(&root, None)? {
            let Ok(body) = std::fs::read_to_string(root.join(&path)) else {
                continue;
            };
            if body.contains('\0') {
                continue;
            }
            for (index, line) in body.lines().enumerate() {
                if line.contains(word) {
                    expected.push((path.clone(), index.saturating_add(1)));
                }
            }
        }
        let rows: Vec<&str> = found
            .text
            .lines()
            .skip(1)
            .filter(|row| !row.starts_with("not shown") && !row.starts_with("skipped"))
            .collect();
        let shown = expected.len().min(MAX_SHOWN_MATCHES);
        assert!(rows.len() <= shown, "seed {seed}: at most the cap");
        for (row, &(ref path, number)) in rows.iter().zip(&expected) {
            assert!(
                row.starts_with(&format!("{path}:{number}: ")),
                "seed {seed}: {row} is {path}:{number}"
            );
        }
        assert_eq!(
            found
                .record
                .get("matches")
                .and_then(lgwks_std::json::Value::as_u64),
            Some(u64::try_from(expected.len())?),
            "seed {seed}: the exact total"
        );
        let truncated = found
            .text
            .lines()
            .next()
            .is_some_and(|head| head.contains("the first"));
        assert_eq!(
            truncated,
            rows.len() < expected.len(),
            "seed {seed}: a cut is said exactly when there is one"
        );
        assert!(
            !found.text.contains("inside git"),
            "seed {seed}: nothing from .git"
        );
        assert!(
            found.text.contains("binary files") || !root.join("bin.dat").exists(),
            "seed {seed}: the binary is counted"
        );
        assert_eq!(
            grep(&root, &asked, &keep, &never).map_err(|why| why.to_string())?,
            found,
            "seed {seed}: replay"
        );
        let listed = glob(
            &root,
            &Glob {
                pattern: String::from("*.txt"),
                path: String::new(),
            },
            &never,
        )
        .map_err(|why| why.to_string())?;
        let txt: Vec<String> = git_oracle(&root, None)?
            .into_iter()
            .filter(|path| path.ends_with(".txt"))
            .collect();
        let paths: Vec<&str> = listed
            .text
            .lines()
            .skip(1)
            .filter(|row| !row.starts_with("skipped"))
            .collect();
        assert_eq!(paths, txt, "seed {seed}: the glob is the filter, sorted");
    }
    Ok(())
}

/// A start path that leaves the tree, passes a symlink or names `.git` is refused by
/// type; a start that names a file searches that one file.
#[test]
fn a_search_start_outside_through_a_link_or_into_git_is_refused() -> TestResult {
    let root = scratch("search-start")?;
    put(&root, "src/a.rs", b"alpha\n")?;
    put(&root, ".git/config", b"alpha\n")?;
    crate::os_names::symlink("src", root.join("link"))?;
    for start in ["../", "/etc", ".git", "src/../..", "link", "link/a.rs"] {
        match walk(&root, start, &never) {
            Err(Unwalkable::Outside(_)) => {}
            other => return Err(format!("{start}: {other:?}").into()),
        }
    }
    assert!(matches!(
        walk(&root, "nothing", &never),
        Err(Unwalkable::Missing(_))
    ));
    assert!(matches!(
        walk(&root.join("gone"), "", &never),
        Err(Unwalkable::Unopened(ref at, std::io::ErrorKind::NotFound)) if at == "."
    ));
    assert_eq!(
        walk(&root, "src/a.rs", &never)
            .map_err(|why| format!("{why:?}"))?
            .files,
        vec![String::from("src/a.rs")]
    );
    assert_eq!(
        walk(&root, "./", &never)
            .map_err(|why| format!("{why:?}"))?
            .files,
        vec![String::from("src/a.rs")]
    );
    Ok(())
}

/// A catastrophic regex returns over a long line, a pattern past its bound is
/// refused by type, an unclosed glob class is refused, and case folding is asked for.
#[test]
fn a_hostile_pattern_returns_or_is_refused_by_type() -> TestResult {
    let root = scratch("search-redos")?;
    put(
        &root,
        "a.txt",
        format!("{}!\nAlpha\n", "a".repeat(200_000)).as_bytes(),
    )?;
    let keep = |text: &str| text.to_owned();
    let ask = |pattern: &str, ignore_case: bool| Grep {
        pattern: pattern.to_owned(),
        path: String::new(),
        include: None,
        ignore_case,
    };
    let found = grep(&root, &ask("(a*)*b", false), &keep, &never).map_err(|why| why.to_string())?;
    assert!(
        found.text.starts_with("no match in 1 files searched"),
        "{}",
        found.text
    );
    assert!(matches!(
        grep(&root, &ask(&"a".repeat(2000), false), &keep, &never),
        Err(Unsearched::Regex(_))
    ));
    assert!(matches!(
        grep(&root, &ask("(", false), &keep, &never),
        Err(Unsearched::Regex(_))
    ));
    assert!(matches!(
        glob(
            &root,
            &Glob {
                pattern: String::from("[a"),
                path: String::new()
            },
            &never,
        ),
        Err(Unsearched::Glob(_))
    ));
    let folded =
        grep(&root, &ask("^alpha$", true), &keep, &never).map_err(|why| why.to_string())?;
    assert!(folded.text.contains("a.txt:2: Alpha"), "{}", folded.text);
    let long = grep(&root, &ask("!", false), &keep, &never).map_err(|why| why.to_string())?;
    assert!(
        long.text.contains("[line of 200001 bytes]"),
        "a long line is cut around its match"
    );
    Ok(())
}

/// A secret the redactor knows, in a dotfile no `.gitignore` names, is shown masked
/// and cannot be found by a pattern that probes for it.
#[test]
fn a_known_secret_is_masked_in_a_grep_and_cannot_be_probed() -> TestResult {
    let root = scratch("search-secret")?;
    put(&root, ".env", b"TOKEN=hunter2-sekrit-value\n")?;
    put(
        &root,
        "hunter2-sekrit-value.txt",
        b"TOKEN in a named file\n",
    )?;
    let redactor = Redactor::new([String::from("hunter2-sekrit-value")]);
    let observe = |text: &str| redactor.observed(text);
    let ask = |pattern: &str| Grep {
        pattern: pattern.to_owned(),
        path: String::new(),
        include: None,
        ignore_case: false,
    };
    let shown = grep(&root, &ask("TOKEN"), &observe, &never).map_err(|why| why.to_string())?;
    assert!(
        shown.text.contains(".env:1: TOKEN=*") && !shown.text.contains("hunter2"),
        "{}",
        shown.text
    );
    assert!(
        shown.text.contains("*.txt:1: TOKEN in a named file"),
        "a path is masked too: {}",
        shown.text
    );
    let probed = grep(&root, &ask("hunter2"), &observe, &never).map_err(|why| why.to_string())?;
    assert!(probed.text.starts_with("no match"), "{}", probed.text);
    Ok(())
}

/// A walk whose root will not open says which path failed and the kind of error,
/// rather than a bare refusal (larry#1029). The kind must reach what the model sees.
#[test]
fn a_search_root_that_cannot_open_keeps_why() -> TestResult {
    let root = scratch("search-unopened")?;
    let gone = root.join("gone");
    let why = match walk(&gone, "", &never) {
        Err(why) => why,
        Ok(walked) => return Err(format!("walked a missing root: {walked:?}").into()),
    };
    assert_eq!(
        why,
        Unwalkable::Unopened(String::from("."), std::io::ErrorKind::NotFound)
    );
    assert_eq!(
        Unsearched::Start(why).to_string(),
        "path . could not be opened: entity not found"
    );
    Ok(())
}
