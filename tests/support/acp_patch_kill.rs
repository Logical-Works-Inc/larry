//! The kill -9 journey of a multi-file patch (larry#640), against the shipped
//! `larry acp` binary. A trigger on the ledger holds the binary after the last
//! write and before it clears the undo record; it is killed there, and the next
//! start on the same state directory gives every file back.
//!
//! Source: SQLite's atomic commit (sqlite.org/atomiccommit.html), the rollback
//! journal this undo record follows, and `kill -9` (POSIX SIGKILL), which runs
//! no handler.

use std::error::Error;
use std::fs;
use std::path::Path;

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::json::{self, json};

use crate::acp_agent::prompt;
use crate::acp_session::{SESSION_POLICY, agent, scripted};
use crate::json_at::At;
use crate::mock_model;
use crate::origin::fixture;

/// The one failure deadline the journeys wait on (larry#268).
#[path = "deadline.rs"]
mod deadline;

/// What every journey returns.
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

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

/// Waits until the last write of the patch is on disk: from there the binary is
/// held in the record's removal, so the state it is killed in does not move.
fn written(work: &Path) -> TestResult {
    deadline::await_event("the last write of the patch", || {
        Ok((!work.join("b.txt").try_exists()?).then_some(()))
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

/// A kill -9 after the writes and before the record is cleared: the next start
/// gives the folder back exactly as it was, and says so.
#[test]
fn a_binary_killed_mid_patch_is_undone_by_the_next_start() -> TestResult {
    let (state, work) = fixture()?;
    fs::write(work.path().join("a.txt"), "alpha\n")?;
    fs::write(work.path().join("b.txt"), "beta\n")?;
    let before = names(work.path())?;
    let reply = patch_reply();
    let replies = [reply.as_str(), r#"{"done":"recovered"}"#];
    mock_model::run(scripted(61, &replies), |mock| -> TestResult {
        let mut killed = agent(state.path(), mock, Some(SESSION_POLICY))?;
        let session = killed.open(work.path())?;
        let store = Connection::open(state.path().join("executor.db"))?;
        store.execute_batch(HOLD)?;
        killed.send(&prompt(2, &session, "patch"))?;
        written(work.path())?;
        killed.kill_9()?;
        store.execute_batch("DROP TRIGGER hold")?;
        drop(store);
        assert_eq!(
            fs::read_to_string(work.path().join("a.txt"))?,
            "ALPHA\n",
            "the kill left the patch written"
        );
        assert_eq!(records(state.path())?, 1, "its record was kept");

        let mut next = agent(state.path(), mock, Some(SESSION_POLICY))?;
        let session = next.open(work.path())?;
        let (_, answer) = next.call(&prompt(2, &session, "again"))?;
        assert_eq!(*answer.at("/result/stopReason")?, "end_turn", "{answer}");
        next.logged("\"patch_recovery\":\"undone\"")?;
        assert_eq!(names(work.path())?, before, "no file, folder or temporary");
        assert_eq!(fs::read_to_string(work.path().join("a.txt"))?, "alpha\n");
        assert_eq!(fs::read_to_string(work.path().join("b.txt"))?, "beta\n");
        assert_eq!(records(state.path())?, 0, "the record is cleared");
        let report = json::to_string(answer.at("/result/_meta/larry/report")?)?;
        assert!(
            !report.contains("patched"),
            "the new session patched nothing"
        );
        Ok(())
    })
}
