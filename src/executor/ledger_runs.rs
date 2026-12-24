//! The running tasks a person may withdraw from outside them (larry#772, ADR 0221): one row per
//! tenant and task, written while the run holds its lock and read before each of its effects,
//! while each of its commands runs and once more as its report is sealed. A child module so the
//! connection stays private to the ledger.

use std::path::Path;

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension as _};
use lgwks_std::json::{Value, json};

use super::Ledger;
use crate::executor::{ExecError, Shelves, Task, identity, recovery, state_dir};

/// Schema of the running tasks, ledger step 20.
pub(super) const RUNNING_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS running_tasks(tenant TEXT NOT NULL, \
    task_id TEXT NOT NULL, repo TEXT NOT NULL, \
    withdrawn INTEGER NOT NULL DEFAULT 0 CHECK (withdrawn IN (0, 1)), PRIMARY KEY(tenant, task_id));";

/// Most rows of one tenant read at once.
const MAX_LISTED: i64 = 1_024;

/// The denial a withdrawn run's receipt carries.
pub(in crate::executor) const WITHDRAWN: &str = "gate: fence: withdrawn by the operator";

/// One run's own row.
#[derive(Clone, Copy)]
pub(in crate::executor) struct Withdrawal<'a> {
    /// The run's ledger.
    pub(in crate::executor) ledger: &'a Ledger,
    /// The state directory its lock lives under.
    pub(in crate::executor) state: &'a Path,
    /// The tenant it runs as, the only one that may withdraw it.
    pub(in crate::executor) tenant: &'a str,
    /// The run's id.
    pub(in crate::executor) task_id: &'a str,
    /// The repository it works on, which names it to a person.
    pub(in crate::executor) repo: &'a Path,
}

impl Withdrawal<'_> {
    /// Lists this run as running, after the rows dead runs left are dropped. The caller holds
    /// the run's lock, which is what makes the row a live one.
    pub(in crate::executor) fn begin(self) -> Result<(), ExecError> {
        self.ledger.live_runs(self.state, self.tenant)?;
        self.ledger
            .conn
            .execute(
                "INSERT OR REPLACE INTO running_tasks (tenant, task_id, repo) VALUES (?1, ?2, ?3)",
                rusqlite::params![self.tenant, self.task_id, self.repo.display().to_string()],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }

    /// Whether the run was withdrawn.
    pub(in crate::executor) fn asked(self) -> Result<bool, ExecError> {
        self.ledger.run_withdrawn(self.tenant, self.task_id)
    }

    /// Ends the run's row and says whether it was withdrawn: the one point after which a
    /// withdrawal finds no running task, so none that was accepted is ever missed.
    pub(in crate::executor) fn end(self) -> Result<bool, ExecError> {
        self.ledger
            .conn
            .query_row(
                "DELETE FROM running_tasks WHERE tenant = ?1 AND task_id = ?2 RETURNING withdrawn",
                rusqlite::params![self.tenant, self.task_id],
                |row| row.get::<_, bool>(0),
            )
            .optional()
            .map(|withdrawn| withdrawn == Some(true))
            .map_err(ExecError::Sql)
    }
}

impl Ledger {
    /// Whether `tenant`'s running task `task_id` was withdrawn. A task with no row was not.
    pub(in crate::executor) fn run_withdrawn(
        &self,
        tenant: &str,
        task_id: &str,
    ) -> Result<bool, ExecError> {
        self.conn
            .query_row(
                "SELECT withdrawn FROM running_tasks WHERE tenant = ?1 AND task_id = ?2",
                rusqlite::params![tenant, task_id],
                |row| row.get::<_, bool>(0),
            )
            .optional()
            .map(|withdrawn| withdrawn == Some(true))
            .map_err(ExecError::Sql)
    }

    /// `tenant`'s live runs as (task id, repository, withdrawn), oldest first. A row whose run
    /// holds no lock any more was left by a run that sealed nothing or was killed: it is dropped.
    pub(in crate::executor) fn live_runs(
        &self,
        state: &Path,
        tenant: &str,
    ) -> Result<Vec<(String, String, bool)>, ExecError> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT task_id, repo, withdrawn FROM running_tasks WHERE tenant = ?1 \
                 ORDER BY task_id LIMIT ?2",
            )
            .map_err(ExecError::Sql)?;
        let rows = statement
            .query_map(rusqlite::params![tenant, MAX_LISTED], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(ExecError::Sql)?
            .collect::<Result<Vec<(String, String, bool)>, rusqlite::Error>>()
            .map_err(ExecError::Sql)?;
        let mut live = Vec::with_capacity(rows.len());
        for row in rows {
            if recovery::run_held(state, &row.0) {
                live.push(row);
                continue;
            }
            self.conn
                .execute(
                    "DELETE FROM running_tasks WHERE tenant = ?1 AND task_id = ?2",
                    rusqlite::params![tenant, row.0],
                )
                .map_err(ExecError::Sql)?;
        }
        Ok(live)
    }

    /// Marks `tenant`'s live task `task_id` withdrawn; `false` when the tenant runs no such task.
    pub(in crate::executor) fn withdraw_run(
        &self,
        state: &Path,
        tenant: &str,
        task_id: &str,
    ) -> Result<bool, ExecError> {
        self.live_runs(state, tenant)?;
        let marked = self
            .conn
            .execute(
                "UPDATE running_tasks SET withdrawn = 1 WHERE tenant = ?1 AND task_id = ?2",
                rusqlite::params![tenant, task_id],
            )
            .map_err(ExecError::Sql)?;
        Ok(marked > 0)
    }
}

/// The store of the state directory `read` names with the selected tenant, or `None` where no
/// run ever made a store: a question about running tasks or checkpoints never creates one.
pub(super) fn existing(
    read: &impl Fn(&str) -> Option<String>,
) -> Result<Option<(Ledger, std::path::PathBuf, String)>, ExecError> {
    let state = state_dir(read)?;
    if !state
        .join("executor.db")
        .try_exists()
        .map_err(ExecError::StateDir)?
    {
        return Ok(None);
    }
    let ledger = Ledger::open(&state)?;
    let (_, tenant) = ledger.selected_tenant(&state, read)?;
    Ok(Some((ledger, state, tenant)))
}

/// The selected tenant's running tasks, oldest first, each as `task_id`, `repo` and whether it
/// is already `withdrawn`.
///
/// # Errors
///
/// The state directory, tenant and store refusals.
pub fn running_tasks(read: impl Fn(&str) -> Option<String>) -> Result<Value, ExecError> {
    let Some((ledger, state, tenant)) = existing(&read)? else {
        return Ok(json!([]));
    };
    Ok(Value::Array(
        ledger
            .live_runs(&state, &tenant)?
            .into_iter()
            .map(|(task_id, repo, withdrawn)| {
                json!({"task_id": task_id, "repo": repo, "withdrawn": withdrawn})
            })
            .collect(),
    ))
}

/// Withdraws the selected tenant's running task `task_id`: its running command's group is killed,
/// no later effect of it is dispatched and its receipt is rejected, naming the withdrawal.
/// `false` when the tenant runs no such task.
///
/// # Errors
///
/// The state directory, tenant and store refusals.
pub fn withdraw_task(
    read: impl Fn(&str) -> Option<String>,
    task_id: &str,
) -> Result<bool, ExecError> {
    let Some((ledger, state, tenant)) = existing(&read)? else {
        return Ok(false);
    };
    ledger.withdraw_run(&state, &tenant, task_id)
}

/// The live rows the ledger holds: (task id, repository, withdrawn), oldest first.
pub(in crate::executor) type LiveRows = Vec<(String, String, bool)>;

/// The selected tenant's live rows beside its row text, or an empty list beside empty
/// text when no run ever made a store (a question about work never creates one).
/// The surface projection maps these into the workspace board (larry#484, ADR 0258).
///
/// # Errors
///
/// The state directory, tenant and store refusals.
pub(in crate::executor) fn workspace_rows(
    read: &impl Fn(&str) -> Option<String>,
) -> Result<(String, LiveRows), ExecError> {
    let Some((ledger, state, tenant)) = existing(read)? else {
        return Ok((String::new(), Vec::new()));
    };
    let rows = ledger.live_runs(&state, &tenant)?;
    Ok((tenant, rows))
}

/// Withdraws, as [`withdraw_task`] does, the running run of the keyed `task` as the
/// tenant `read` selects: the run a submit of that document names, derived the same way
/// the run derived it, so another tenant's ask names another run (larry#837). Answers its
/// task id, or `None` when the tenant runs no such run.
///
/// # Errors
///
/// The state directory, tenant and store refusals.
pub(crate) fn withdraw_keyed(
    shelves: &Shelves,
    read: impl Fn(&str) -> Option<String>,
    task: &Task,
) -> Result<Option<String>, ExecError> {
    let state = state_dir(&read)?;
    if !state
        .join("executor.db")
        .try_exists()
        .map_err(ExecError::StateDir)?
    {
        return Ok(None);
    }
    let (ledger, tenant, tenant_text) = Ledger::open_selected_on(Some(shelves), &state, &read)?;
    let task_id = identity::run_id(task, &tenant, |former| {
        Ok(ledger.holds_report(&tenant_text, former)?
            || recovery::stands(&ledger, &state, &tenant_text, former)?)
    })?;
    ledger
        .withdraw_run(&state, &tenant_text, &task_id)
        .map(|marked| marked.then_some(task_id))
}

/// Seeded simulations of many tenants withdrawing runs over one store (larry#772).
#[cfg(all(test, unix))]
#[path = "sim_withdraw.rs"]
mod sim;
