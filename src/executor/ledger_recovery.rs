//! The failed recovery attempts of each journal a sweep kept (larry#866): one
//! `recovery_attempts` row per task. The ledger owns the SQL; [`crate::executor::recovery`]
//! orders its window by the counts.

use std::collections::BTreeMap;

use lgwks_deps::storefront::rusqlite;

use super::Ledger;
use crate::executor::ExecError;

/// Schema of the recovery attempts, migration step 23 (larry#866).
pub(super) const ATTEMPTS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS recovery_attempts(\
    task_id TEXT PRIMARY KEY, attempts INTEGER NOT NULL CHECK (attempts >= 1));";

impl Ledger {
    /// Each task's failed recovery attempts; a task with no row has none.
    pub(crate) fn recovery_attempts(&self) -> Result<BTreeMap<String, i64>, ExecError> {
        let mut statement = self
            .conn
            .prepare("SELECT task_id, attempts FROM recovery_attempts")
            .map_err(ExecError::Sql)?;
        let mapped = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(ExecError::Sql)?;
        mapped
            .collect::<Result<BTreeMap<String, i64>, rusqlite::Error>>()
            .map_err(ExecError::Sql)
    }

    /// One sweep's outcome, in one transaction: each of `kept` counts one more attempt, and
    /// each of `gone` (set aside, or no longer a journal) loses its row.
    pub(crate) fn note_recovery(&self, kept: &[String], gone: &[String]) -> Result<(), ExecError> {
        let transaction = self.conn.unchecked_transaction().map_err(ExecError::Sql)?;
        for task in kept {
            transaction
                .execute(
                    "INSERT INTO recovery_attempts (task_id, attempts) VALUES (?1, 1) \
                     ON CONFLICT (task_id) DO UPDATE SET attempts = attempts + 1",
                    rusqlite::params![task],
                )
                .map_err(ExecError::Sql)?;
        }
        for task in gone {
            transaction
                .execute(
                    "DELETE FROM recovery_attempts WHERE task_id = ?1",
                    rusqlite::params![task],
                )
                .map_err(ExecError::Sql)?;
        }
        transaction.commit().map_err(ExecError::Sql)
    }
}
