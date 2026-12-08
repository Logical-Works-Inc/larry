//! The state tree is its owner's alone (larry#782): the shipped `larry exec` is started
//! under umask 000 and the directories of its state tree are read while its command holds
//! the run open. A tree an earlier release left wide open is narrowed by the next run.
//!
//! Source: CWE-732 (incorrect permission assignment) and the POSIX file mode creation mask.

use std::error::Error;
use std::fs::{self, Permissions};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::coverage::forward;
use crate::exec_cli::deadline::await_fifo_writer;
use crate::exec_cli::{
    TempDir, TestResult, fixture, live_group_pid, make_fifo, report_of, task_json,
};
use crate::larry_guard::Larry;
use crate::read_grant::path_with;

/// The directories of the state tree a run holds open: the state directory, `ws`, `journals`
/// and the run's `ws/<task>`, each with its permission bits.
fn modes(state: &Path) -> Result<Vec<(PathBuf, u32)>, Box<dyn Error>> {
    let mut paths = vec![
        state.to_path_buf(),
        state.join("ws"),
        state.join("journals"),
    ];
    for entry in fs::read_dir(state.join("ws"))? {
        paths.push(entry?.path());
    }
    paths
        .into_iter()
        .map(|path| {
            let mode = fs::metadata(&path)?.permissions().mode() & 0o777;
            Ok((path, mode))
        })
        .collect()
}

/// Runs the shipped `larry exec` under umask 000 over `state`, reads the tree's modes while
/// its one command is blocked on a pipe, then lets it finish and checks it was accepted.
fn modes_of_an_open_umask_run(state: &Path) -> Result<Vec<(PathBuf, u32)>, Box<dyn Error>> {
    let (_state, origin) = fixture()?;
    let scratch = TempDir::new()?;
    let hold = scratch.path().join("hold");
    make_fifo(&hold)?;
    let acceptance = format!(r#"[["sh","-c","cat < {}"]]"#, hold.display());
    let task = task_json(origin.path(), "HEAD", &acceptance);
    // The key file beside the state tree, never the operator's home: the `sh`
    // wrapper builds the child itself, so it names the key the shared support
    // would inject (larry#913).
    let mut command = Command::new("sh");
    command
        .args(["-c", r#"umask 000 && exec "$0" exec"#])
        .arg(env!("CARGO_BIN_EXE_larry"))
        .env_clear()
        .env("PATH", path_with(scratch.path())?)
        .env("LARRY_STATE_DIR", state);
    crate::journal_key::keyed_command(&mut command, &[("LARRY_STATE_DIR", state.as_os_str())])?;
    forward(&mut command);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = Larry::spawn(&mut command)?;
    let mut stdin = child.stdin.take().ok_or("the child has no stdin")?;
    stdin.write_all(task.as_bytes())?;
    drop(stdin);
    let writer = await_fifo_writer(&hold)?;
    live_group_pid(&state.join("executor.db"))?;
    let seen = modes(state);
    drop(writer);
    let output = child.wait_with_output()?;
    report_of(&output)?;
    assert_eq!(output.status.code(), Some(0), "the run is accepted");
    seen
}

/// Every directory of `seen` is its owner's alone, and the four of them were there to read.
fn assert_owner_only(seen: &[(PathBuf, u32)]) {
    assert_eq!(seen.len(), 4, "state, ws, journals and one run: {seen:?}");
    for &(ref path, mode) in seen {
        assert_eq!(mode, 0o700, "{} is open to others", path.display());
    }
}

#[test]
fn exec_keeps_its_state_tree_owner_only_under_an_open_umask() -> TestResult {
    let held = TempDir::new()?;
    assert_owner_only(&modes_of_an_open_umask_run(&held.path().join("state"))?);
    Ok(())
}

#[test]
fn exec_narrows_a_state_tree_an_earlier_release_left_open() -> TestResult {
    let held = TempDir::new()?;
    let state = held.path().join("state");
    for directory in [state.clone(), state.join("ws"), state.join("journals")] {
        fs::create_dir_all(&directory)?;
        fs::set_permissions(&directory, Permissions::from_mode(0o777))?;
    }
    assert_owner_only(&modes_of_an_open_umask_run(&state)?);
    Ok(())
}
