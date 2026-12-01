//! The session checkpoints of the executor ledger (larry#886, part 1 of larry#302): one row per
//! tenant and session, rewritten before every step, holding the step count, the copy's base
//! commit, the copy's git tree, and the session's whole state as JSON (its conversation, pinned
//! facts and the records of every step). A tenant holds at most [`MAX_CHECKPOINTS`] rows, and a
//! new session past that lets the tenant's oldest row go, in the same transaction. Every read
//! and write names the exact tenant. A child module so the connection stays private.

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension as _};
use lgwks_macros::Error;
use lgwks_std::json::{self, Value, json};

use super::Ledger;
use super::runs::existing;
use crate::executor::ExecError;

/// Schema of the session checkpoints, ledger step 22. `written` orders one tenant's rows: one
/// past the tenant's highest at every write, so no clock decides which row is oldest.
pub(super) const CHECKPOINT_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS session_checkpoints(\
    tenant TEXT NOT NULL, task_id TEXT NOT NULL, step INTEGER NOT NULL CHECK (step >= 0), \
    base TEXT, tree TEXT, state TEXT NOT NULL, written INTEGER NOT NULL, \
    PRIMARY KEY (tenant, task_id));";

/// Most checkpoints one tenant holds.
pub(in crate::executor) const MAX_CHECKPOINTS: i64 = 1_024;

/// Largest stored state of one checkpoint, in bytes. The conversation stays inside its model
/// window and the step records inside 256 times 21 KiB, so a real session stays well under it.
pub(in crate::executor) const MAX_CHECKPOINT_BYTES: usize = 16 << 20;

/// One session's checkpoint before one step.
pub(in crate::executor) struct Checkpoint<'a> {
    /// The tenant the session runs as.
    pub(in crate::executor) tenant: &'a str,
    /// The session's task id.
    pub(in crate::executor) task_id: &'a str,
    /// Steps that ran before it.
    pub(in crate::executor) step: usize,
    /// The copy's base commit; `None` for a session in the folder itself.
    pub(in crate::executor) base: Option<&'a str>,
    /// The copy's git tree now; `None` without a copy, or once the commands removed it.
    pub(in crate::executor) tree: Option<String>,
    /// The session's state.
    pub(in crate::executor) state: Value,
}

/// Why a checkpoint was not written. The session goes on: its secondary fault says this.
#[derive(Debug, Error)]
pub(in crate::executor) enum CheckpointError {
    /// The state is past its bound.
    #[error("the checkpoint is {bytes} bytes, past its bound of {bound}")]
    TooLarge {
        /// The encoded state's bytes.
        bytes: usize,
        /// The bound.
        bound: usize,
    },
    /// The state could not be encoded.
    #[error("the checkpoint could not be encoded: {0}")]
    Encode(#[source] json::Error),
    /// The ledger refused the write.
    #[error("the checkpoint could not be stored: {0}")]
    Store(#[source] rusqlite::Error),
    /// The step count does not fit the ledger's integer.
    #[error("the checkpoint's step does not fit: {0}")]
    Step(#[source] std::num::TryFromIntError),
    /// The copy's tree could not be read.
    #[error("the copy's tree could not be read: {0}")]
    Tree(#[source] ExecError),
}

impl Ledger {
    /// Writes `row` as its session's checkpoint, after letting the tenant's oldest other rows go
    /// so it holds at most `bound`, in one transaction. A state past `max_bytes` writes nothing.
    pub(in crate::executor) fn checkpoint_save(
        &self,
        row: &Checkpoint<'_>,
        bound: i64,
        max_bytes: usize,
    ) -> Result<(), CheckpointError> {
        let state = json::to_string(&row.state).map_err(CheckpointError::Encode)?;
        if state.len() > max_bytes {
            return Err(CheckpointError::TooLarge {
                bytes: state.len(),
                bound: max_bytes,
            });
        }
        let step = i64::try_from(row.step).map_err(CheckpointError::Step)?;
        let transaction = self
            .conn
            .unchecked_transaction()
            .map_err(CheckpointError::Store)?;
        transaction
            .execute(
                "DELETE FROM session_checkpoints WHERE rowid IN (SELECT rowid FROM \
                 session_checkpoints WHERE tenant = ?1 AND task_id <> ?2 ORDER BY written LIMIT \
                 MAX(0, (SELECT COUNT(*) FROM session_checkpoints WHERE tenant = ?1 \
                 AND task_id <> ?2) - ?3 + 1))",
                rusqlite::params![row.tenant, row.task_id, bound],
            )
            .map_err(CheckpointError::Store)?;
        transaction
            .execute(
                "INSERT INTO session_checkpoints (tenant, task_id, step, base, tree, state, written) \
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, COALESCE(MAX(written), 0) + 1 \
                 FROM session_checkpoints WHERE tenant = ?1 \
                 ON CONFLICT (tenant, task_id) DO UPDATE SET step = excluded.step, \
                 base = excluded.base, tree = excluded.tree, state = excluded.state, \
                 written = excluded.written",
                rusqlite::params![row.tenant, row.task_id, step, row.base, row.tree, state],
            )
            .map_err(CheckpointError::Store)?;
        transaction.commit().map_err(CheckpointError::Store)
    }

    /// `tenant`'s checkpoints, newest first, each its task id, step, base and tree.
    fn checkpoint_list(&self, tenant: &str) -> Result<Vec<Value>, ExecError> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT task_id, step, base, tree FROM session_checkpoints WHERE tenant = ?1 \
                 ORDER BY written DESC LIMIT ?2",
            )
            .map_err(ExecError::Sql)?;
        let rows = statement
            .query_map(rusqlite::params![tenant, MAX_CHECKPOINTS], |row| {
                Ok(json!({
                    "task_id": row.get::<_, String>(0)?,
                    "step": row.get::<_, i64>(1)?,
                    "base": row.get::<_, Option<String>>(2)?,
                    "tree": row.get::<_, Option<String>>(3)?,
                }))
            })
            .map_err(ExecError::Sql)?;
        rows.collect::<Result<_, _>>().map_err(ExecError::Sql)
    }

    /// `tenant`'s checkpoint of `task_id`, its state read back, or `None` when it holds none.
    fn checkpoint_load(&self, tenant: &str, task_id: &str) -> Result<Option<Value>, ExecError> {
        let row: Option<(i64, Option<String>, Option<String>, String)> = self
            .conn
            .query_row(
                "SELECT step, base, tree, state FROM session_checkpoints \
                 WHERE tenant = ?1 AND task_id = ?2",
                [tenant, task_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(ExecError::Sql)?;
        let Some((step, base, tree, state)) = row else {
            return Ok(None);
        };
        let state: Value =
            json::from_str(&state).map_err(|cause| ExecError::CheckpointDamaged {
                task_id: task_id.to_owned(),
                cause,
            })?;
        Ok(Some(json!({
            "task_id": task_id,
            "step": step,
            "base": base,
            "tree": tree,
            "state": state,
        })))
    }
}

/// The selected tenant's session checkpoints, newest first: each task id, the steps that ran
/// before it, and its copy's base commit and tree. A state directory no run made lists none and
/// creates nothing.
///
/// # Errors
///
/// The state directory, tenant and store refusals.
pub fn task_checkpoints(read: impl Fn(&str) -> Option<String>) -> Result<Value, ExecError> {
    let Some((ledger, _, tenant)) = existing(&read)? else {
        return Ok(json!([]));
    };
    ledger.checkpoint_list(&tenant).map(Value::Array)
}

/// The selected tenant's checkpoint of `task_id` with its whole state, or `None` when the tenant
/// holds none of that id.
///
/// # Errors
///
/// The state directory, tenant and store refusals, and a stored state that is not JSON.
pub fn task_checkpoint(
    read: impl Fn(&str) -> Option<String>,
    task_id: &str,
) -> Result<Option<Value>, ExecError> {
    let Some((ledger, _, tenant)) = existing(&read)? else {
        return Ok(None);
    };
    ledger.checkpoint_load(&tenant, task_id)
}

/// The checkpoint rows' bound, tenant scoping and byte bound (larry#886).
#[cfg(test)]
#[path = "ledger_checkpoints_tests.rs"]
mod tests;
