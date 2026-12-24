//! Seeded simulations of the start gate (larry#645): a held command runs only once
//! released, whatever else reaches its standard input before that closes, and a released one
//! gets its words, its environment and an empty standard input. Sources: POSIX `read`, which
//! fails at end of file before a newline, and pipe(7) end of file once the last writer closes,
//! which is all a kill -9 of the owner leaves behind.

use std::io::{self, Write as _};
use std::process::{Command, Output, Stdio};

use lgwks_std::seeded::Seeded;

use super::{held_child, release};
use crate::executor::command::Place;
use crate::executor::rlimit::{CommandLimits, Which};
use crate::executor::run::command_for;
use crate::executor::sim_tree::{path_env, scratch};

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds each sweep runs; each seed starts one process.
const SEEDS: u64 = 128;

/// The limits a held command is built under: a tenant's shipped row (larry#499).
const ROW: CommandLimits = CommandLimits::SHIPPED;

/// What an owner may leave on the gate without releasing it: nothing, a torn word, another
/// word, the release word with its newline lost or with anything around it.
const UNRELEASED: [&[u8]; 7] = [b"", b"g", b"go", b"stop\n", b" go\n", b"go go\n", b"\ngo\n"];

/// Pieces a hostile word is built from: everything a shell would act on.
const PIECES: [&str; 14] = [
    " ", "'", "\"", "$HOME", ";", "&&", "*", "\n", "\\", "é", "-n", "--", "`id`", "$(id)",
];

/// Starts the held `command`, releases it and returns what it printed.
fn released((mut command, _): (Command, String)) -> io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    release(&mut child)?;
    child.wait_with_output()
}

#[test]
fn sim_a_held_command_runs_only_once_released() -> TestResult {
    let directory = scratch("larry-hold")?;
    let path = path_env()?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let ran = directory.join(format!("ran-{seed}"));
        let argv = [String::from("touch"), ran.display().to_string()];
        let (mut command, _) = command_for(&argv, Place::Open(&directory), &path, ROW)?;
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = command.spawn()?;
        if rng.below(3)? == 0 {
            release(&mut child)?;
            assert_eq!(child.wait()?.code(), Some(0), "seed {seed}: released");
            assert!(ran.exists(), "seed {seed}: a released command runs");
            continue;
        }
        let left = *UNRELEASED
            .get(rng.index(UNRELEASED.len())?)
            .ok_or("a word")?;
        let mut gate = child.stdin.take().ok_or("the gate")?;
        gate.write_all(left)?;
        drop(gate);
        assert_eq!(child.wait()?.code(), Some(99), "seed {seed}: {left:?}");
        assert!(!ran.exists(), "seed {seed}: ran on {left:?}");
    }
    Ok(())
}

#[test]
fn sim_a_released_command_keeps_its_words_and_environment() -> TestResult {
    let directory = scratch("larry-hold-words")?;
    let path = path_env()?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        // The witness is a shell's own `printf` over its positional words: a host `printf`
        // may take a leading `--` as its own (ubuntu 26.04 did).
        let mut argv = ["sh", "-c", "printf '<%s>' \"$@\"", "sh"]
            .map(String::from)
            .to_vec();
        for _ in 0..=rng.index(4)? {
            let mut word = String::new();
            for _ in 0..rng.index(5)? {
                word.push_str(PIECES.get(rng.index(PIECES.len())?).ok_or("a piece")?);
            }
            argv.push(word);
        }
        let want: String = argv
            .iter()
            .skip(4)
            .map(|word| format!("<{word}>"))
            .collect();
        let said = released(command_for(&argv, Place::Open(&directory), &path, ROW)?)?;
        assert_eq!(
            String::from_utf8(said.stdout)?,
            want,
            "seed {seed}: {argv:?}"
        );
    }
    let run = |program: &str| -> Result<(Command, String), crate::executor::ExecError> {
        command_for(
            &[String::from(program)],
            Place::Open(&directory),
            &path,
            ROW,
        )
    };
    let environment = released(run("env")?)?;
    let listed = String::from_utf8(environment.stdout)?;
    let mut names: Vec<&str> = listed.lines().collect();
    names.sort_unstable();
    let home = format!("HOME={}", directory.display());
    let search = format!("PATH={path}");
    assert_eq!(
        names,
        [home.as_str(), "LANG=C", search.as_str()],
        "the gate adds no name to the command's environment"
    );
    let read = released(run("cat")?)?;
    assert_eq!(read.status.code(), Some(0), "cat ends at once");
    assert!(read.stdout.is_empty(), "the command's own input is empty");
    Ok(())
}

/// larry#499: a command never starts with an unbounded file size: the gate sets its limits
/// before it becomes the command.
#[test]
fn sim_a_command_runs_under_its_tenants_limits() -> TestResult {
    let directory = scratch("larry-hold-limits")?;
    let path = path_env()?;
    let argv = ["/bin/dash", "-c", "ulimit -f; ulimit -n"].map(String::from);
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let file_mib = 1 + rng.below(512)?;
        let open_files = 32 + rng.below(160)?;
        let limits = ROW
            .with(Which::FileSize, file_mib)
            .and_then(|row| row.with(Which::OpenFiles, open_files))?;
        let said = released(command_for(&argv, Place::Open(&directory), &path, limits)?)?;
        assert_eq!(
            String::from_utf8(said.stdout)?,
            format!("{}\n{open_files}\n", file_mib * 2_048),
            "seed {seed}"
        );
    }
    Ok(())
}

#[test]
fn a_gate_that_is_gone_refuses_the_release() -> TestResult {
    let directory = scratch("larry-hold-gone")?;
    let (mut command, _) = command_for(
        &[String::from("true")],
        Place::Open(&directory),
        &path_env()?,
        ROW,
    )?;
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn()?;
    child.kill()?;
    // `try_wait` reaps without closing the gate, so the write below meets a closed reader.
    while child.try_wait()?.is_none() {
        std::thread::yield_now();
    }
    assert_eq!(
        release(&mut child).err().map(|error| error.kind()),
        Some(io::ErrorKind::BrokenPipe),
        "a gate nobody reads is a typed refusal"
    );
    assert!(
        release(&mut child).is_err(),
        "a command is released at most once"
    );
    Ok(())
}

/// A child of the executor's own is held the same way (larry#1065): it runs only once released,
/// with the environment it names alone, and a program the host lacks is refused before the gate.
#[test]
fn sim_a_held_child_runs_only_once_released_with_its_own_environment() -> TestResult {
    let directory = scratch("larry-hold-child")?;
    for seed in 0..32_u64 {
        let mut rng = Seeded::from_seed(seed);
        let ran = directory.join(format!("ran-{seed}"));
        let mut child = Command::new("sh");
        child
            .args(["-c", "env > \"$0\"; pwd >> \"$0\""])
            .arg(&ran)
            .env("PATH", path_env()?)
            .env("SEED", seed.to_string())
            .current_dir(&*directory);
        let mut held = held_child(&child)?.spawn()?;
        if rng.below(2)? == 0 {
            drop(held.stdin.take());
            assert_eq!(held.wait()?.code(), Some(99), "seed {seed}");
            assert!(!ran.exists(), "seed {seed}: ran unreleased");
            continue;
        }
        release(&mut held)?;
        assert_eq!(held.wait()?.code(), Some(0), "seed {seed}");
        let said = std::fs::read_to_string(&ran)?;
        assert!(said.contains(&format!("SEED={seed}\n")), "{said}");
        assert!(!said.contains("CARGO"), "the executor's own: {said}");
        assert!(
            said.ends_with(&format!("{}\n", directory.display())),
            "{said}"
        );
    }
    let mut absent = Command::new("no-such-git");
    absent.env("PATH", path_env()?);
    let refused = held_child(&absent).err().ok_or("a missing program")?;
    assert_eq!(refused.kind(), io::ErrorKind::NotFound);
    Ok(())
}
