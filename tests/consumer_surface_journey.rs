//! What a person who types `larry` finds after the repository's own gates left the shipped
//! binary (Director 2026-12-02, larry#903): the retired words are unknown whatever follows them
//! and write nothing, help names only what runs, the retired settings are not read, and the state
//! directory a retired `larry eval` left behind is inert data that no door will run a task from.
//!
//! Source: POSIX exit status and stream conventions, CWE-59 (a link into the state directory) and
//! the refusal text `larry help` prints. Requirement proved: a word that is no command costs the
//! person nothing, whatever their shell history, an agent's guess or an old README told them to
//! type.

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
#[path = "support/origin.rs"]
mod origin;

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use larry_cli::{spawn_larry_args, stderr_of};
use lgwks_std::json::{self, Value};
use lgwks_std::seeded::Seeded;
use origin::{TempDir, fixture};

/// What every journey here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The words that were subcommands before the gates became tests.
const RETIRED: [&str; 7] = [
    "eval",
    "governance",
    "tracker",
    "mascot",
    "mutants",
    "rerank",
    "local-ci",
];

/// The same words in full-width letters, as a keyboard layout or a paste can leave them.
const FULLWIDTH: [&str; 7] = [
    "\u{ff45}\u{ff56}\u{ff41}\u{ff4c}",
    "\u{ff47}\u{ff4f}\u{ff56}\u{ff45}\u{ff52}\u{ff4e}\u{ff41}\u{ff4e}\u{ff43}\u{ff45}",
    "\u{ff54}\u{ff52}\u{ff41}\u{ff43}\u{ff4b}\u{ff45}\u{ff52}",
    "\u{ff4d}\u{ff41}\u{ff53}\u{ff43}\u{ff4f}\u{ff54}",
    "\u{ff4d}\u{ff55}\u{ff54}\u{ff41}\u{ff4e}\u{ff54}\u{ff53}",
    "\u{ff52}\u{ff45}\u{ff52}\u{ff41}\u{ff4e}\u{ff4b}",
    "\u{ff4c}\u{ff4f}\u{ff43}\u{ff41}\u{ff4c}\u{ff0d}\u{ff43}\u{ff49}",
];

/// What follows a word on a command line that remembers the old surface.
const TAILS: [&[&str]; 10] = [
    &[],
    &["--check"],
    &["--report"],
    &["--preview"],
    &["write"],
    &["--svg", "out.svg"],
    &["--pet", "pet"],
    &["--root", "."],
    &["verdict", "settings.yml", "artifacts", "jobs.json"],
    &["--price-in", "0.30", "--price-out", "1.20"],
];

/// The refusal of a word no row of the help table names.
const UNKNOWN: &str =
    "larry: unknown arguments; run `larry help` for every subcommand and its LARRY_* variables\n";

/// The words a consumer's `larry help` lists, in order.
const COMMANDS: [&str; 15] = [
    "help", "mcp", "acp", "run", "model", "exec", "verify", "key", "route", "limits", "floor",
    "withdraw", "task", "code", "serve",
];

/// What a snapshot holds of one entry: its bytes when it is a file, and when it was last written.
type Entry = (Option<Vec<u8>>, SystemTime);

/// Every file and directory under `root` with its bytes and its modification time, so a write,
/// a rewrite of the same bytes and a removal each change the answer.
fn snapshot(root: &Path) -> Result<BTreeMap<PathBuf, Entry>, Box<dyn Error>> {
    let mut seen = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            let held = if meta.is_dir() {
                pending.push(path.clone());
                None
            } else if meta.is_file() {
                Some(fs::read(&path)?)
            } else {
                Some(Vec::new())
            };
            seen.insert(path, (held, meta.modified()?));
        }
    }
    Ok(seen)
}

/// `larry <args>` in `cwd` under a cleared environment, with `extra` set and nothing on stdin.
fn larry_in(
    cwd: &Path,
    args: &[OsString],
    extra: &[(&str, &OsStr)],
) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .envs(extra.iter().copied());
    coverage::forward(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(larry_guard::Larry::spawn(&mut command)?.wait_with_output()?)
}

/// A checkout as the retired commands saw it: a tracker to render, a mascot to draw, documents to
/// govern.
fn checkout() -> Result<TempDir, Box<dyn Error>> {
    let tree = TempDir::new()?;
    fs::create_dir_all(tree.join("tools/tracker"))?;
    fs::create_dir_all(tree.join("docs"))?;
    fs::write(tree.join("tools/tracker/tracker.json"), "{}")?;
    fs::write(
        tree.join("tools/tracker/template.html"),
        "<p>__TRACKER_DATA__</p>",
    )?;
    fs::write(tree.join("docs/larry-mascot.svg"), "stale\n")?;
    fs::write(tree.join("INVARIANTS.md"), "# invariants\n")?;
    Ok(tree)
}

/// A person, an agent or an old README types a retired word, in the spellings a keyboard, a paste
/// and a shell history produce, with whatever flags it used to take: every one is an unknown
/// word, exit 1, nothing on stdout, the one refusal line, and the checkout holds the same bytes
/// at the same times. Bug caught: a word that still dispatches renders the tracker or the mascot
/// into the checkout, or reads a flag as a command. Ninety-six seeded draws.
#[test]
fn sim_a_retired_word_is_unknown_with_any_tail_and_writes_nothing() -> TestResult {
    let tree = checkout()?;
    let before = snapshot(&tree)?;
    let mut rng = Seeded::from_seed(0x0903_0001);
    for draw in 0..96_u32 {
        let which = usize::try_from(rng.below(7)?)?;
        let word = *RETIRED.get(which).ok_or("a retired word")?;
        let wide = *FULLWIDTH.get(which).ok_or("a full-width word")?;
        let spelled = match rng.below(9)? {
            0 => word.to_owned(),
            1 => format!("--{word}"),
            2 => format!("-{word}"),
            3 => word.to_uppercase(),
            4 => format!("{word} "),
            5 => format!(" {word}"),
            6 => format!("{word}\u{200b}"),
            7 => format!("{word}s"),
            _ => wide.to_owned(),
        };
        let tail = *TAILS
            .get(usize::try_from(rng.below(10)?)?)
            .ok_or("a tail")?;
        let mut args = vec![OsString::from(&spelled)];
        args.extend(tail.iter().map(OsString::from));
        let output = larry_in(&tree, &args, &[])?;
        assert_eq!(
            output.status.code(),
            Some(1),
            "draw {draw}: {spelled:?} {tail:?}"
        );
        assert!(
            output.stdout.is_empty(),
            "draw {draw}: {spelled:?} printed something"
        );
        assert_eq!(
            stderr_of(&output),
            UNKNOWN,
            "draw {draw}: {spelled:?} {tail:?}"
        );
        assert_eq!(
            snapshot(&tree)?,
            before,
            "draw {draw}: {spelled:?} {tail:?} changed the checkout"
        );
    }
    Ok(())
}

/// An old install leaves `larry-local-ci`, `larry-rerank` and `larry-demo` as links to the one
/// binary on a `PATH`, an agent invents a flag, a shell glob expands to two thousand words, a
/// paste is one long line or bytes no encoding names: whatever the shape, the binary answers with
/// an exit code of its own (never a panic's 101, never a signal), prints no panic, and leaves the
/// checkout at the same bytes and times. A retired name as the program name changes nothing about
/// the answer: the same words give the same exit code and output under every name. Bug caught: a
/// dispatcher that reads the program name, or unwraps an argument it assumed was text.
#[test]
fn a_stranger_shape_of_command_line_never_crashes_and_the_program_name_decides_nothing()
-> TestResult {
    let tree = checkout()?;
    let before = snapshot(&tree)?;
    let bin = TempDir::new()?;
    let names = ["larry-local-ci", "larry-rerank", "larry-demo", "eval"];
    for name in names {
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_larry"), bin.join(name))?;
    }
    let mut not_text = b"ev".to_vec();
    not_text.extend_from_slice(&[0xff, 0xfe, b'a', b'l']);
    let shapes: Vec<(&str, Vec<OsString>)> = vec![
        ("an empty word", vec![OsString::new()]),
        ("two dashes", vec![OsString::from("--")]),
        ("one dash", vec![OsString::from("-")]),
        ("a short help flag", vec![OsString::from("-h")]),
        ("a long help flag", vec![OsString::from("--help")]),
        ("a version flag", vec![OsString::from("--version")]),
        (
            "bytes no encoding names",
            vec![OsString::from_vec(not_text)],
        ),
        (
            "a 100 KiB word",
            vec![OsString::from("e".repeat(100 * 1024))],
        ),
        (
            "two thousand retired words",
            vec![OsString::from("eval"); 2000],
        ),
        (
            "a retired word under exec",
            vec![OsString::from("exec"), OsString::from("eval")],
        ),
        (
            "help twice",
            vec![OsString::from("help"), OsString::from("help")],
        ),
    ];
    for shape in &shapes {
        let (story, args) = (&shape.0, &shape.1);
        let plain = larry_in(&tree, args, &[])?;
        let said = format!("{story}: {}", stderr_of(&plain));
        assert!(
            matches!(plain.status.code(), Some(0..=2)),
            "{said}: exit {:?}",
            plain.status.code()
        );
        assert!(!said.contains("panicked"), "{said}");
        assert_eq!(snapshot(&tree)?, before, "{story} changed the checkout");
        for name in names {
            let mut command = Command::new(bin.join(name));
            command
                .args(args)
                .current_dir(&tree)
                .env_clear()
                .env("PATH", std::env::var("PATH")?);
            coverage::forward(&mut command);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let under = larry_guard::Larry::spawn(&mut command)?.wait_with_output()?;
            assert_eq!(
                under.status.code(),
                plain.status.code(),
                "{story} as {name}"
            );
            assert_eq!(under.stdout, plain.stdout, "{story} as {name}");
            assert_eq!(under.stderr, plain.stderr, "{story} as {name}");
        }
        assert_eq!(
            snapshot(&tree)?,
            before,
            "{story} under a retired name changed the checkout"
        );
    }
    Ok(())
}

/// Asking help about a retired word is asking help: words after `help` still get the help, and
/// the retired word is not in it. A consumer's help lists the fifteen commands that run, once
/// each, in order, and no retired binary, setting or command.
#[test]
fn help_lists_exactly_what_runs_and_a_retired_word_after_it_changes_nothing() -> TestResult {
    let tree = checkout()?;
    let plain = larry_in(&tree, &[OsString::from("help")], &[])?;
    assert_eq!(plain.status.code(), Some(0), "{}", stderr_of(&plain));
    assert!(plain.stderr.is_empty(), "help is silent on stderr");
    let help = String::from_utf8(plain.stdout.clone())?;
    let rows: Vec<&str> = help
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter_map(|rest| rest.split_once(' ').map(|(name, _)| name))
        .collect();
    assert_eq!(rows, COMMANDS, "the commands that run, in order, once each");
    for gone in [
        "larry-local-ci",
        "larry-rerank",
        "larry-demo",
        "LARRY_EVAL",
        "larry eval",
        "larry governance",
        "larry tracker",
        "larry mascot",
        "larry mutants",
        "tools/tracker",
    ] {
        assert!(!help.contains(gone), "help still names {gone}: {help}");
    }
    for word in RETIRED {
        let asked = larry_in(&tree, &[OsString::from("help"), OsString::from(word)], &[])?;
        assert_eq!(asked.status.code(), Some(0), "help {word}");
        assert_eq!(
            asked.stdout, plain.stdout,
            "help {word} prints the one help"
        );
        assert!(asked.stderr.is_empty(), "help {word} is silent on stderr");
    }
    Ok(())
}

/// The settings of the retired command are not read: a shell that still exports the old price
/// variables, malformed or huge, gets the same `larry limits` answer as one that does not, and no
/// door makes the directory `larry eval` used. Bug caught: a setting read by a command that is
/// gone still refuses or reprices something that remains.
#[test]
fn a_retired_setting_changes_nothing_and_makes_no_eval_directory() -> TestResult {
    let (state, origin) = fixture()?;
    let state_env = [("LARRY_STATE_DIR", state.as_os_str())];
    let plain = spawn_larry_args(&["limits"], &state_env, b"")?.wait_with_output()?;
    assert_eq!(plain.status.code(), Some(0), "{}", stderr_of(&plain));
    let stale = [
        ("LARRY_STATE_DIR", state.as_os_str()),
        ("LARRY_EVAL_PRICE_IN", OsStr::new("-1")),
        ("LARRY_EVAL_PRICE_OUT", OsStr::new("not a price")),
        ("LARRY_EVAL_PRICE_CACHED", OsStr::new("1e999")),
        ("LARRY_EVAL_PRICE_CACHE_WRITE", OsStr::new("")),
    ];
    let with = spawn_larry_args(&["limits"], &stale, b"")?.wait_with_output()?;
    assert_eq!(
        (with.status.code(), &with.stdout, &with.stderr),
        (plain.status.code(), &plain.stdout, &plain.stderr),
        "the retired prices change the answer"
    );
    let task = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["true"]]}}"#,
        origin.path().display()
    );
    let ran = spawn_larry_args(&["exec"], &stale, task.as_bytes())?.wait_with_output()?;
    let report: Value = json::from_slice(&ran.stdout)?;
    assert_eq!(ran.status.code(), Some(0), "{}", stderr_of(&ran));
    assert_eq!(report.get("accepted").and_then(Value::as_bool), Some(true));
    assert!(
        !state.join("eval").exists(),
        "no door makes the eval directory"
    );
    Ok(())
}

/// A person who ran `larry eval` last month and was killed mid-run has `<state>/eval/origin-N-M`
/// and its lock file. No code sweeps them now, and none may run a task from them: a normal task
/// runs and leaves those entries byte for byte and tick for tick as they were, and a task naming
/// one of them (by path, by a `..` detour, by a link from somewhere allowed, or the directory
/// itself or the state directory) is refused as inside the state, with one stderr line, nothing
/// on stdout and no workspace made. Bug caught: the evaluator's narrower door left behind would
/// let a task read the state directory through its own path.
#[test]
fn a_leftover_eval_origin_is_inert_and_no_task_runs_from_it() -> TestResult {
    let (state, origin) = fixture()?;
    let eval = state.join("eval");
    let leftover = eval.join("origin-4242-0");
    fs::create_dir_all(leftover.join("src"))?;
    fs::write(leftover.join("src/lib.rs"), "pub fn old() {}\n")?;
    fs::write(eval.join("origin-4242-0.lock"), b"")?;
    fs::write(eval.join("origin-4243-9.lock"), b"")?;
    let env = [("LARRY_STATE_DIR", state.as_os_str())];
    let run = |repo: &Path| -> Result<Output, Box<dyn Error>> {
        let task = format!(
            r#"{{"repo":"{}","base":"HEAD","acceptance":[["true"]]}}"#,
            repo.display()
        );
        Ok(spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?)
    };
    let before = snapshot(&eval)?;
    let ran = run(origin.path())?;
    let report: Value = json::from_slice(&ran.stdout)?;
    assert_eq!(ran.status.code(), Some(0), "{}", stderr_of(&ran));
    assert_eq!(report.get("accepted").and_then(Value::as_bool), Some(true));
    assert_eq!(
        snapshot(&eval)?,
        before,
        "a normal task touched the leftovers"
    );

    let elsewhere = TempDir::new()?;
    let link = elsewhere.join("origin");
    std::os::unix::fs::symlink(&leftover, &link)?;
    let detour = eval.join("..").join("eval").join("origin-4242-0");
    let ways: [&Path; 5] = [&leftover, &detour, &link, &eval, &state];
    for way in ways {
        let workspaces = fs::read_dir(&state)?.count();
        let refused = run(way)?;
        let said = stderr_of(&refused);
        assert_eq!(refused.status.code(), Some(1), "{}: {said}", way.display());
        assert!(
            refused.stdout.is_empty(),
            "{}: printed a report",
            way.display()
        );
        assert_eq!(said.lines().count(), 1, "{}: {said:?}", way.display());
        assert!(
            said.starts_with("exec repository is inside the state directory: "),
            "{}: refused for the wrong reason: {said}",
            way.display()
        );
        assert_eq!(
            snapshot(&eval)?,
            before,
            "{}: a refusal touched the leftovers",
            way.display()
        );
        assert_eq!(
            fs::read_dir(&state)?.count(),
            workspaces,
            "{}: a refusal made something",
            way.display()
        );
    }
    Ok(())
}
