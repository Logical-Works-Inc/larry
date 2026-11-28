//! The kill -9 journey of a multi-file patch (larry#640, larry#696), against the
//! shipped binary. A `larry eval` session task patches its folder directly on the
//! host; a trigger on the ledger holds the binary after the last write and before
//! it clears the undo record; it is killed there, and the next start on the same
//! state directory gives every file back. `larry acp` on a host with no
//! container patches a copy it throws away (larry#507), so it cannot show this.
//!
//! Source: SQLite's atomic commit (sqlite.org/atomiccommit.html), the rollback
//! journal this undo record follows, and `kill -9` (POSIX SIGKILL), which runs
//! no handler.

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::json::json;

use crate::eval_arm::{FLASH, TestResult, operator, spawn_arm};
use crate::larry_guard::Larry;
use crate::mock_model::{self, Config, Handle};
use crate::origin;

/// The one failure deadline the journeys wait on (larry#268).
#[path = "../support/deadline.rs"]
mod deadline;

/// A patch that updates `a.txt`, creates `new/c.txt` and last removes `b.txt`.
const PATCH: &str = "*** Begin Patch\n*** Update File: a.txt\n@@\n-alpha\n+ALPHA\n*** Add File: new/c.txt\n+gamma\n*** Delete File: b.txt\n*** End Patch\n";

/// Statements that never return once the patch's record is being cleared.
const HOLD: &str = "CREATE TRIGGER hold BEFORE DELETE ON patch_writes BEGIN \
    SELECT count(*) FROM (WITH RECURSIVE turn(x) AS \
    (SELECT 1 UNION ALL SELECT x + 1 FROM turn) SELECT x FROM turn); END";

/// The model reply that carries [`PATCH`].
fn patch_reply() -> String {
    let digest = |text: &str| lgwks_std::hash::blake3(text.as_bytes()).to_hex();
    json!({"patch":{"text":PATCH,
        "expect_digests":{"a.txt":digest("alpha\n"),"b.txt":digest("beta\n")}}})
    .to_string()
}

/// The session task's folder under `state`, once the last write of the patch is
/// on disk there: from then the binary is held in the record's removal, so the
/// state it is killed in does not move.
fn written(state: &Path) -> TestResult<PathBuf> {
    deadline::await_event("the last write of the patch", || {
        let entries = match fs::read_dir(state.join("eval")) {
            Ok(entries) => entries,
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(cause) => return Err(Box::<dyn Error>::from(cause)),
        };
        for entry in entries {
            let entry = entry?;
            // The sweep's lock file sits beside the task folders.
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let folder = entry.path();
            if folder.join("new/c.txt").try_exists()? && !folder.join("b.txt").try_exists()? {
                return Ok(Some(folder));
            }
        }
        Ok(None)
    })
}

/// How many undo records the state directory holds.
fn records(state: &Path) -> TestResult<i64> {
    let store = Connection::open(state.join("executor.db"))?;
    Ok(store.query_row("SELECT count(*) FROM patch_writes", [], |row| row.get(0))?)
}

/// The names in `folder`, sorted.
fn names(folder: &Path) -> TestResult<Vec<String>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        found.push(entry?.file_name().to_string_lossy().into_owned());
    }
    found.sort();
    Ok(found)
}

/// Runs one `larry exec` of `true` in `repo` on `state`, the next start, and
/// returns what it said on standard error.
fn next_start(state: &Path, repo: &Path) -> TestResult<String> {
    let task = json!({"repo": repo.to_string_lossy(), "base": "HEAD", "acceptance": [["true"]]});
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .arg("exec")
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .env("LARRY_STATE_DIR", state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::coverage::forward(&mut command);
    let mut child = Larry::spawn(&mut command)?;
    let mut stdin = child.stdin.take().ok_or("child stdin was not piped")?;
    stdin.write_all(task.to_string().as_bytes())?;
    drop(stdin);
    let output = child.wait_with_output()?;
    let said = String::from_utf8(output.stderr)?;
    assert_eq!(output.status.code(), Some(0), "the next start runs: {said}");
    Ok(said)
}

/// A kill -9 after the writes and before the record is cleared: the next start
/// gives the folder back exactly as it was, and says so.
#[test]
fn a_binary_killed_mid_patch_is_undone_by_the_next_start() -> TestResult {
    let (state, repo) = origin::fixture()?;
    let store = Connection::open(state.path().join("executor.db"))?;
    store.execute_batch(HOLD)?;
    let set = json!({"name": "mid-patch", "tasks": [{
        "id": "patched",
        "files": {"a.txt": "alpha\n", "b.txt": "beta\n"},
        "goal": "patch",
        "path": "session",
        "write": ["a.txt"],
        "acceptance": ["true"],
    }]})
    .to_string();
    let config = Config {
        contents: vec![patch_reply(), String::from(r#"{"done":"ok"}"#)],
        ..Config::seeded(61)
    };
    let folder = mock_model::run(config, |handle: &Handle| -> TestResult<PathBuf> {
        let mut env = operator(state.path(), handle.addr(), &FLASH, "1");
        env.push((
            "LARRY_POLICY",
            OsString::from(
                "file.read,file.write,process.spawn,model.invoke,model.command,net.egress",
            ),
        ));
        let mut child = spawn_arm(&env, false)?;
        let mut stdin = child.stdin.take().ok_or("child stdin was not piped")?;
        stdin.write_all(set.as_bytes())?;
        drop(stdin);
        let folder = written(state.path())?;
        child.kill()?;
        child.wait()?;
        Ok(folder)
    })?;
    store.execute_batch("DROP TRIGGER hold")?;
    drop(store);
    assert_eq!(
        fs::read_to_string(folder.join("a.txt"))?,
        "ALPHA\n",
        "the kill left the patch written"
    );
    assert_eq!(records(state.path())?, 1, "its record was kept");

    let said = next_start(state.path(), repo.path())?;
    assert!(said.contains("\"patch_recovery\":\"undone\""), "{said}");
    assert_eq!(
        names(&folder)?,
        [".git", "a.txt", "b.txt"],
        "no file, folder or temporary"
    );
    assert_eq!(fs::read_to_string(folder.join("a.txt"))?, "alpha\n");
    assert_eq!(fs::read_to_string(folder.join("b.txt"))?, "beta\n");
    assert_eq!(records(state.path())?, 0, "the record is cleared");
    Ok(())
}
