//! Every test start of the executor names its own journal key file (larry#913).
//!
//! Source: MEASURED 2026-12-04 (larry#913): the real `~/.config/larry` held
//! 95,720 entries on the Mac and 33,448 on Oracle, nearly all
//! `journal.key.adopted.<blake3 of a state dir>` marks of state directories the
//! suite has since removed. `HostKey::for_start` puts the adoption mark beside
//! the key file, and a start that names no `LARRY_JOURNAL_KEY_FILE` uses
//! `$HOME/.config/larry/journal.key`, the person's real home, so every test
//! state directory left one mark there forever. The two rules below hold the
//! source tree to the repair: a file that starts the executor names the key
//! variable, and a file that starts the shipped binary names the key it injects.

use std::error::Error;
use std::fs;
use std::path::Path;

#[path = "support/rust_files.rs"]
mod rust_files;

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The variable naming the key file, as `src/executor/journal_key.rs` reads it.
const KEY_VARIABLE: &str = "LARRY_JOURNAL_KEY_FILE";

/// The calls that build executor settings or take the host key: every start of
/// the executor goes through one of them.
const START_CALLS: [&str; 4] = [
    "Settings::from_env",
    "Settings::remote_from_env",
    "Settings::remote_shelved",
    "HostKey::from_env",
];

/// The shipped doors that read the operator's real environment by design: their
/// key is the person's own, and every journey that drives them goes through a
/// spawn helper that names a key file of its own.
const PRODUCTION_DOORS: [&str; 12] = [
    "src/executor.rs",
    "src/executor/keys.rs",
    "src/acp.rs",
    "src/embed.rs",
    "src/mcp/tools.rs",
    "src/serve/submit.rs",
    "src/bin/larry.rs",
    "src/bin/larry/eval_cli.rs",
    "src/bin/larry/run_cli.rs",
    "src/bin/larry/serve_cli.rs",
    "src/tui.rs",
    "src/serve.rs",
];

/// The spell of a test file that starts the shipped binary itself, however it is
/// wrapped: direct, under `sh -c`, under `/usr/bin/time`, or behind a wrapper
/// argv. `larry-local-ci` never reaches the executor, so its own spell is out.
const COMMAND_SPELL: &str = "env!(\"CARGO_BIN_EXE_larry\")";
/// The support builders that start every `larry` child one way; each names the
/// key file it injects beside a state directory in the child's environment.
const BUILDERS: [&str; 6] = [
    "tests/support/larry_cli.rs",
    "tests/support/larry_child.rs",
    "tests/support/serve_cli.rs",
    "tests/support/route_spawn.rs",
    "tests/support/pty.rs",
    "tests/support/eval_arm.rs",
];

/// Every `.rs` file under `src/` and `tests/`, as `(relative path, bytes)`,
/// bounded by the walker.
fn sources() -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    for path in rust_files::rust_files(vec![root.join("src"), root.join("tests")])? {
        let relative = path.strip_prefix(root)?.to_string_lossy().into_owned();
        let text = fs::read_to_string(&path)?;
        out.push((relative, text));
    }
    Ok(out)
}

/// The relative paths that name `needle` and not `required`, except `exempt`.
fn missing(
    sources: &[(String, String)],
    needle: &str,
    required: &str,
    exempt: &[&str],
) -> Vec<String> {
    sources
        .iter()
        .filter(|entry| {
            entry.1.contains(needle)
                && !entry.1.contains(required)
                && !exempt.contains(&entry.0.as_str())
        })
        .map(|entry| entry.0.clone())
        .collect()
}

/// A test file that starts the executor names the key file its start uses, so
/// no run of the suite writes a mark into the operator's home (larry#913).
#[test]
fn every_executor_start_in_test_code_names_its_own_key_file() -> TestResult {
    let sources = sources()?;
    let mut unnamed = Vec::new();
    for needle in START_CALLS {
        unnamed.extend(missing(&sources, needle, KEY_VARIABLE, &PRODUCTION_DOORS));
    }
    unnamed.sort();
    unnamed.dedup();
    assert!(
        unnamed.is_empty(),
        "these files start the executor and name no {KEY_VARIABLE}: {unnamed:?}"
    );
    Ok(())
}

/// A test file that starts the shipped binary itself, with a state directory in
/// the child's environment, names the shared journal key injection. Every file
/// that builds a child names `journal_key`, so the key each child takes is the
/// one beside its own state tree (larry#913).
#[test]
fn every_larry_child_spawner_names_the_key_file_it_injects() -> TestResult {
    let sources = sources()?;
    for builder in BUILDERS {
        let text = sources
            .iter()
            .find(|entry| entry.0 == builder)
            .map(|entry| &entry.1)
            .ok_or_else(|| format!("{builder} is gone from the source tree"))?;
        assert!(
            text.contains("journal_key"),
            "{builder} starts larry children and names no shared journal key injection"
        );
    }
    let mut unnamed = Vec::new();
    for entry in &sources {
        let injects = entry.1.contains("journal_key");
        if entry.1.contains(COMMAND_SPELL) && entry.1.contains("LARRY_STATE_DIR") && !injects {
            unnamed.push(entry.0.clone());
        }
    }
    unnamed.sort();
    assert!(
        unnamed.is_empty(),
        "these files build a larry child with a state directory and name no journal key injection: {unnamed:?}"
    );
    Ok(())
}

#[path = "support/journal_key.rs"]
mod journal_key;

#[path = "support/temp_dir.rs"]
mod temp_dir;

/// The guard behind every journey state tree removes the key tree beside it
/// when it drops, so no journey leaves a key or a mark behind (larry#913).
/// The support names only the path; the product's first start mints the key
/// there, so the guard owns the whole tree either way.
#[test]
fn a_temp_guard_removes_its_key_beside_it_when_it_drops() -> TestResult {
    let guard = temp_dir::TempDir::new()?;
    let (name, key) = journal_key::keyed_env(&[("LARRY_STATE_DIR", guard.path().as_os_str())])?
        .ok_or("the guard names a state directory")?;
    let sidecar = key
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or("the key file has no directory")?;
    // The product mints the key there on its first start; the guard owns the
    // whole tree either way.
    std::fs::create_dir_all(&sidecar)?;
    assert!(
        sidecar.try_exists()?,
        "the key tree beside its tree is named"
    );
    let named = format!("{name}={}", key.display());
    let mut command = std::process::Command::new("true");
    journal_key::keyed_command(
        &mut command,
        &[("LARRY_STATE_DIR", guard.path().as_os_str())],
    )?;
    let injected: Vec<_> = command.get_envs().collect();
    assert!(
        injected.iter().any(|&(var, val)| {
            var == std::ffi::OsStr::new(name) && val == Some(key.as_os_str())
        }),
        "the shared injection names the key file on the child: {named}"
    );
    // The product mints the key there on its first start; the guard owns the
    // whole tree either way.
    std::fs::create_dir_all(&sidecar)?;
    drop(guard);
    assert!(
        !sidecar.try_exists()?,
        "the key tree beside a removed guard is removed: {named}"
    );
    Ok(())
}
