//! larry#645: a kill -9 of the shipped `larry exec` between a command's spawn and its ledger
//! row leaves nothing of that command running, and nothing of it ever ran. Source: SQLite's
//! one-writer lock (a held `IMMEDIATE` transaction blocks the executor's insert, so the kill
//! lands before the row exists), SIGKILL (no destructor runs) and pipe end of file.

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use lgwks_deps::storefront::rusqlite::Connection;

use super::held_group::ledger_rows;
use crate::exec_cli::deadline::{PATIENCE, await_fifo_writer, await_until};
use crate::exec_cli::{
    TempDir, TestResult, fixture, make_fifo, report_of, run_exec, spawn_larry_args, task_json,
};

/// Every process whose command line holds `marker`.
fn marked(marker: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let listed = Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=,args="])
        .output()?;
    assert!(listed.status.success(), "ps lists the processes");
    Ok(String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter(|line| line.contains(marker))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect())
}

/// Kills whatever still carries the marker when the journey ends, so a failed run leaves no
/// process behind.
struct Strays(String);

impl Strays {
    /// Kills every marked process.
    fn end(&self) -> Result<(), Box<dyn Error>> {
        let pids = marked(&self.0)?;
        if !pids.is_empty() {
            Command::new("kill").arg("-9").args(pids).status()?;
        }
        Ok(())
    }
}

/// Cleanups whose refusal could not even be written, counted so one is never silent.
static UNSAID: AtomicU64 = AtomicU64::new(0);

impl Drop for Strays {
    fn drop(&mut self) {
        if let Err(cause) = self.end() {
            let mut errors = io::stderr().lock();
            let said = writeln!(errors, "{{\"strays\":\"kept\",\"refused\":\"{cause}\"}}");
            if said.is_err() {
                UNSAID.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// The host's git, one that finds its own helpers when called by its full path.
fn host_git() -> Result<PathBuf, Box<dyn Error>> {
    let path = std::env::var_os("PATH").ok_or("PATH is unset")?;
    for directory in std::env::split_paths(&path) {
        let git = directory.join("git");
        if !git.is_file() {
            continue;
        }
        let mut probe = Command::new(&git);
        probe.arg("--exec-path").env_clear();
        crate::coverage::forward(&mut probe);
        let helpers = probe.output()?;
        let helpers = String::from_utf8_lossy(&helpers.stdout);
        if Path::new(helpers.trim()).join("git-upload-pack").exists() {
            return Ok(git);
        }
    }
    Err("PATH holds no git with its helpers".into())
}

/// A `git` first on PATH that runs the host's and then, after the checkout, waits for one end of
/// file on `hold`: the executor's last step before it spawns the task's first command.
fn git_that_waits_after_checkout(
    directory: &Path,
    hold: &Path,
) -> Result<OsString, Box<dyn Error>> {
    let shim = directory.join("git");
    fs::create_dir_all(directory)?;
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\n'{git}' \"$@\"\nstatus=$?\n\
             case \" $* \" in *\" checkout --detach \"*) read -r line < '{hold}' ;; esac\n\
             exit $status\n",
            git = host_git()?.display(),
            hold = hold.display(),
        ),
    )?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755))?;
    let rest = std::env::var_os("PATH").ok_or("PATH is unset")?;
    let entries = std::iter::once(directory.to_path_buf()).chain(std::env::split_paths(&rest));
    Ok(std::env::join_paths(entries)?)
}

#[test]
fn a_kill_before_the_record_leaves_no_command_running() -> TestResult {
    let (state, origin) = fixture()?;
    let scratch = TempDir::new()?;
    let trivial = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
    report_of(&run_exec(state.path(), &trivial, None)?)?;

    let hold = scratch.path().join("hold");
    let never = scratch.path().join("never");
    make_fifo(&hold)?;
    make_fifo(&never)?;
    let ran = scratch.path().join("ran");
    let own_name = scratch.path().file_name().ok_or("a scratch name")?;
    let marker = format!("larry-held-command-{}", own_name.to_string_lossy());
    let _strays = Strays(marker.clone());
    let path = git_that_waits_after_checkout(&scratch.path().join("bin"), &hold)?;
    // The command writes `ran` the moment it runs and then waits on a fifo nobody writes.
    let acceptance = format!(
        r#"[["sh","-c","echo ran > {}; cat < {}; true","{marker}"]]"#,
        ran.display(),
        never.display(),
    );
    let task = task_json(origin.path(), "HEAD", &acceptance);
    let env = [
        ("LARRY_STATE_DIR", state.path().as_os_str()),
        ("PATH", path.as_os_str()),
    ];
    let mut larry = spawn_larry_args(&["exec"], &env, task.as_bytes())?;

    // The checkout is done and the executor waits on its git: take the ledger's one write lock,
    // then let it go on to spawn the command, whose row it now cannot write.
    let checked_out = await_fifo_writer(&hold)?;
    let ledger = state.path().join("executor.db");
    let writer = Connection::open(&ledger)?;
    writer.execute_batch("BEGIN IMMEDIATE")?;
    drop(checked_out);
    await_until("the command's process", PATIENCE, || {
        Ok((!marked(&marker)?.is_empty()).then_some(()))
    })?;
    larry.kill()?;
    larry.wait()?;
    writer.execute_batch("ROLLBACK")?;
    assert_eq!(ledger_rows(&ledger)?, 0, "the kill landed before the row");

    report_of(&run_exec(state.path(), &trivial, None)?)?;
    await_until("no process of the unrecorded command", PATIENCE, || {
        Ok(marked(&marker)?.is_empty().then_some(()))
    })?;
    assert!(!ran.exists(), "the command ran before it was recorded");
    assert_eq!(ledger_rows(&ledger)?, 0, "the ledger holds no row");
    Ok(())
}
