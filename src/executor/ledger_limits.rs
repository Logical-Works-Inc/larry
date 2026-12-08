//! The tenant's command limits row (larry#499, ADR 0181) and `larry limits`, which prints
//! and changes it. Every command a tenant's task, session or evaluation runs reads this row,
//! through a remote door too, and only this machine's operator writes it.

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension};
use lgwks_std::json::Value;

use super::Ledger;
use crate::executor::rlimit::{CommandLimits, LimitError, Which};
use crate::executor::{ExecError, state_dir};

/// Schema of the per-tenant command limits, version 15 (larry#499): one whole row a tenant.
pub(super) const LIMITS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS tenant_command_limits(\
    tenant TEXT PRIMARY KEY, address_space_mib INTEGER NOT NULL, cpu_seconds INTEGER NOT NULL, \
    processes INTEGER NOT NULL, open_files INTEGER NOT NULL, file_size_mib INTEGER NOT NULL, \
    memory_mib INTEGER NOT NULL, tasks INTEGER NOT NULL);";

/// The row's limit columns, in `Which::ALL` order.
const SELECT: &str = "SELECT address_space_mib, cpu_seconds, processes, open_files, \
    file_size_mib, memory_mib, tasks, report_rows, report_mib, report_days, evidence_rows, \
    evidence_mib, evidence_days FROM tenant_command_limits WHERE tenant = ?1";

/// Writes a whole row, over an earlier one only when `?15` is 1.
const UPSERT: &str = "INSERT INTO tenant_command_limits (tenant, address_space_mib, \
    cpu_seconds, processes, open_files, file_size_mib, memory_mib, tasks, report_rows, \
    report_mib, report_days, evidence_rows, evidence_mib, evidence_days) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14) \
    ON CONFLICT (tenant) DO UPDATE SET \
    address_space_mib = excluded.address_space_mib, cpu_seconds = excluded.cpu_seconds, \
    processes = excluded.processes, open_files = excluded.open_files, \
    file_size_mib = excluded.file_size_mib, memory_mib = excluded.memory_mib, \
    tasks = excluded.tasks, report_rows = excluded.report_rows, \
    report_mib = excluded.report_mib, report_days = excluded.report_days, \
    evidence_rows = excluded.evidence_rows, evidence_mib = excluded.evidence_mib, \
    evidence_days = excluded.evidence_days WHERE ?15 = 1";

impl Ledger {
    /// The row `tenant`'s commands run under, written with the shipped values the first
    /// time it is read.
    ///
    /// # Errors
    ///
    /// The store's error, and [`ExecError::Limit`] for a stored value outside its bounds:
    /// a damaged row runs nothing.
    pub(crate) fn command_limits(&self, tenant: &str) -> Result<CommandLimits, ExecError> {
        if let Some(row) = self.stored_limits(tenant)? {
            return Ok(row);
        }
        self.seed_limits(tenant)?;
        self.stored_limits(tenant)?
            .ok_or(ExecError::Sql(rusqlite::Error::QueryReturnedNoRows))
    }

    /// Writes the shipped row for a `tenant` that has none (ADR 0181). Another process may
    /// have stored the tenant's own row since the caller looked, and that row stays.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub(in crate::executor) fn seed_limits(&self, tenant: &str) -> Result<(), ExecError> {
        self.write_limits(tenant, CommandLimits::SHIPPED, false)
    }

    /// The stored row, checked value by value.
    fn stored_limits(&self, tenant: &str) -> Result<Option<CommandLimits>, ExecError> {
        let stored = self
            .conn
            .query_row(SELECT, rusqlite::params![tenant], |row| {
                let mut values = [0_i64; 13];
                for (column, value) in values.iter_mut().enumerate() {
                    *value = row.get(column)?;
                }
                Ok(values)
            })
            .optional()
            .map_err(ExecError::Sql)?;
        let Some(values) = stored else {
            return Ok(None);
        };
        let mut limits = CommandLimits::SHIPPED;
        for (which, value) in Which::ALL.into_iter().zip(values) {
            let value = u64::try_from(value).map_err(unstorable(which))?;
            limits = limits.with(which, value).map_err(ExecError::Limit)?;
        }
        Ok(Some(limits))
    }

    /// Writes `limits` as `tenant`'s whole row; with `replace` false an existing row stays.
    fn write_limits(
        &self,
        tenant: &str,
        limits: CommandLimits,
        replace: bool,
    ) -> Result<(), ExecError> {
        let mut row = [0_i64; 13];
        for (slot, which) in row.iter_mut().zip(Which::ALL) {
            *slot = i64::try_from(limits.get(which)).map_err(unstorable(which))?;
        }
        let [
            space,
            cpu,
            processes,
            files,
            file,
            memory,
            tasks,
            reports,
            mib,
            days,
            evidence_rows,
            evidence_mib,
            evidence_days,
        ] = row;
        self.conn
            .execute(
                UPSERT,
                rusqlite::params![
                    tenant,
                    space,
                    cpu,
                    processes,
                    files,
                    file,
                    memory,
                    tasks,
                    reports,
                    mib,
                    days,
                    evidence_rows,
                    evidence_mib,
                    evidence_days,
                    i64::from(replace)
                ],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }
}

/// The refusal of a stored number of the limit `which` that does not convert.
fn unstorable(which: Which) -> impl Fn(std::num::TryFromIntError) -> ExecError {
    move |cause| {
        ExecError::Limit(LimitError::Unstorable {
            name: which.name(),
            cause,
        })
    }
}

/// `larry limits [name=value ...]`: applies every word to the selected tenant's row, all or
/// none, and returns the row as it then is.
///
/// # Errors
///
/// [`ExecError::Limit`] for a word that names no limit or a value outside its bounds, with
/// nothing written, and the state directory's and the store's errors.
pub fn command_limits(
    read: impl Fn(&str) -> Option<String>,
    words: &[&str],
) -> Result<Value, ExecError> {
    let state = state_dir(&read)?;
    let ledger = Ledger::open(&state)?;
    let (_, tenant) = ledger.selected_tenant(&state, &read)?;
    let mut limits = ledger.command_limits(&tenant)?;
    for word in words {
        limits = limits.applied(word).map_err(ExecError::Limit)?;
    }
    if !words.is_empty() {
        ledger.write_limits(&tenant, limits, true)?;
    }
    Ok(limits.listed())
}
