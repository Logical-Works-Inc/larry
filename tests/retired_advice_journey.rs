//! What the repository tells a person to type after its gates left the shipped binary (Director
//! 2026-12-02, larry#903): a refusal that says "run `larry <word>`" must name a word `larry help`
//! lists, and a living document that says "cargo run --bin <name>" must name the one binary the
//! package installs. A person who follows advice that names a retired command gets
//! `unknown arguments`, and the repair the refusal promised has no door at all.
//!
//! Source: the refusal texts the library prints (`governance::check`, `mascot::run`,
//! `mutants::run`), the help table of the shipped binary, and POSIX exit status. Requirement
//! proved: no diagnostic points at a command that is gone.

use std::error::Error;
use std::fs;

#[path = "support/temp_dir.rs"]
mod temp_dir;
use std::path::{Path, PathBuf};

#[path = "support/larry_guard.rs"]
mod larry_guard;
use std::collections::BTreeSet;

#[path = "support/journal_key.rs"]
mod journal_key;
use std::ffi::OsString;

#[path = "support/larry_cli.rs"]
mod larry_cli;
use larry_cli::{spawn_larry_args, stderr_of};

#[path = "support/coverage.rs"]
mod coverage;
use temp_dir::TempDir;

/// What every journey here returns.
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The package's root: the tree the governance gate judges.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The words `larry help` lists as commands, as the shipped binary prints them.
fn listed() -> TestResult<BTreeSet<String>> {
    let output = spawn_larry_args(&["help"], &[], b"")?.wait_with_output()?;
    if !output.status.success() {
        return Err(format!("`larry help` failed: {}", stderr_of(&output)).into());
    }
    let help = String::from_utf8(output.stdout)?;
    Ok(help
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(str::to_owned)
        .collect())
}

/// Every word that follows "`larry " or "usage: larry " in `text`: the commands it tells a person
/// to type.
fn advised(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    for marker in ["`larry ", "usage: larry "] {
        for piece in text.split(marker).skip(1) {
            let word: String = piece
                .chars()
                .take_while(|letter| letter.is_ascii_alphanumeric() || *letter == '-')
                .collect();
            if !word.is_empty() {
                words.push(word);
            }
        }
    }
    words
}

/// A copy of the shipped tree without its build output and history, links left out, so a test
/// can break one document of it.
fn copy_tree(from: &Path, to: &Path) -> TestResult {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "target" || name == ".git" {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &to.join(&name))?;
        } else if !kind.is_symlink() {
            fs::copy(entry.path(), to.join(&name))?;
        }
    }
    Ok(())
}

/// A person breaks each gate the way a stale checkout does: the tracker page out of date, the
/// mascot render out of date, the mutation verdict called with the wrong words. Every refusal
/// that tells them what to type names a command `larry help` lists. Bug caught: the diagnostic of
/// a gate that became a test still says "regenerate with `larry tracker`", a command the binary
/// answers with `unknown arguments`, so the repair has no door (larry#903).
#[test]
fn a_refusal_never_tells_a_person_to_run_a_command_larry_does_not_have() -> TestResult {
    let commands = listed()?;
    assert!(
        commands.contains("exec") && commands.len() >= 10,
        "{commands:?}"
    );
    let tree = TempDir::new()?;
    copy_tree(root(), &tree.join("copy"))?;
    let copy = tree.join("copy");
    fs::write(
        copy.join("tools/tracker/index.html"),
        "<p>edited by hand</p>",
    )?;
    let report = lgwks_larry::governance::check(&copy);
    let mut said: Vec<(String, String)> = report
        .errors()
        .iter()
        .map(|error| (String::from("governance"), error.clone()))
        .collect();
    assert!(
        said.iter().any(|pair| pair.1.contains("tracker")),
        "the stale page is refused: {said:?}"
    );
    let stale = tree.join("stale");
    fs::create_dir_all(stale.join("docs"))?;
    fs::write(stale.join("docs/larry-mascot.svg"), b"stale\n")?;
    let args: [OsString; 3] = [
        OsString::from("--check"),
        OsString::from("--root"),
        stale.as_os_str().to_os_string(),
    ];
    let refused = lgwks_larry::mascot::run(&args, &mut Vec::new())
        .err()
        .ok_or("a stale render was accepted")?;
    said.push((String::from("mascot"), refused.to_string()));
    let usage = lgwks_larry::mutants::run(&[OsString::from("verdict")], &mut Vec::new())
        .err()
        .ok_or("a short command line was judged")?;
    said.push((String::from("mutants"), usage.to_string()));
    let mut wrong = Vec::new();
    for pair in &said {
        let (gate, text) = (&pair.0, &pair.1);
        for word in advised(text) {
            if !commands.contains(&word) {
                wrong.push(format!("{gate} says to run `larry {word}`: {text}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "advice with no command behind it:\n{}",
        wrong.join("\n")
    );
    Ok(())
}

/// The markdown files a person reads as instructions: not the decision records, the changelog, the
/// logs or the shipped checklist, which say what was true when they were written.
fn living_documents(dir: &Path, found: &mut Vec<PathBuf>) -> TestResult {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let shown = path.display().to_string();
        let history = [
            "/target",
            "/.git",
            "/docs/adr",
            "/docs/product",
            "/docs/dependencies",
        ]
        .iter()
        .any(|part| shown.ends_with(part))
            || shown.contains("changelog")
            || shown.contains("research")
            || shown.ends_with("/log.md")
            || shown.contains("/docs/log");
        if history {
            continue;
        }
        if path.is_dir() {
            living_documents(&path, found)?;
        } else if path.extension().is_some_and(|ext| ext == "md") {
            found.push(path);
        }
    }
    Ok(())
}

/// A reader follows a `cargo run` or `cargo build` line of a living document: the package builds
/// one binary, `larry`, so a line that names another with `--bin` is a command that fails with
/// "no bin target named" on the reader's machine. Bug caught: `cargo run --locked --bin
/// larry-demo` left in the launch document after the demo binary left the package (larry#903).
#[test]
fn a_document_never_tells_a_reader_to_build_a_binary_the_package_does_not_have() -> TestResult {
    let mut files = Vec::new();
    living_documents(root(), &mut files)?;
    assert!(
        files.len() > 20,
        "the walk found the documents: {}",
        files.len()
    );
    let mut wrong = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file)?;
        for (at, line) in text.lines().enumerate() {
            let builds = line.contains("cargo run") || line.contains("cargo build");
            for piece in line.split("--bin ").skip(1).filter(|_| builds) {
                let name: String = piece
                    .chars()
                    .take_while(|letter| {
                        letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_')
                    })
                    .collect();
                if name != "larry" {
                    let place = file.strip_prefix(root())?.display();
                    wrong.push(format!("{place}:{}: --bin {name}", at.saturating_add(1)));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "binaries no `cargo run` finds:\n{}",
        wrong.join("\n")
    );
    Ok(())
}

/// Commands and binaries the package no longer has, as a reader would type them.
const RETIRED: [&str; 8] = [
    "larry eval",
    "larry governance",
    "larry tracker",
    "larry mascot",
    "larry mutants",
    "larry-rerank",
    "larry-local-ci",
    "cargo local-ci",
];

/// A reader opens the evaluation guide, the architecture notes, the README or the agent rules and
/// finds a retired command in the present tense: "`larry eval` scores one arm", "run `cargo run
/// --bin larry-demo`". The line is a claim that something runs, and it does not. A `verified:`
/// line is the record of when a check last ran and is left alone. Bug caught: a guide that
/// describes the entry point the Director removed (larry#903) sends the reader to a refusal.
#[test]
fn a_reader_facing_document_never_describes_a_command_that_is_gone() -> TestResult {
    let mut files = Vec::new();
    living_documents(root(), &mut files)?;
    let mut wrong = Vec::new();
    for file in files {
        let place = file.strip_prefix(root())?.display().to_string();
        let facing = [
            "README.md",
            "AGENTS.md",
            "CONTRIBUTING.md",
            "docs/evaluation/",
            "docs/architecture/",
        ]
        .iter()
        .any(|start| place.starts_with(start));
        if !facing {
            continue;
        }
        let text = fs::read_to_string(&file)?;
        for (at, line) in text.lines().enumerate() {
            if line.starts_with("verified:") {
                continue;
            }
            for gone in RETIRED.iter().filter(|gone| line.contains(*gone)) {
                wrong.push(format!("{place}:{}: {gone}", at.saturating_add(1)));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "commands no reader can run:\n{}",
        wrong.join("\n")
    );
    Ok(())
}
