//! The model budgets of the executor ledger (larry#672): one `model_budgets` row
//! per tenant and route, so `larry exec`, the terminal session, MCP and ACP spend
//! from one budget whichever process they run in. `crate::model::Limiter` owns the
//! arithmetic and the refusals; this file owns the SQL and the row. A call's hold
//! is part of its row, so a process killed mid-call leaves the hold counted: the
//! gateway may have billed it (CWE-770).

use std::fmt::Display;
use std::sync::Mutex;

use lgwks_deps::storefront::rusqlite::{
    self, OptionalExtension, Row, Transaction, TransactionBehavior,
};

use super::Ledger;
use crate::model::{Book, Budget, Change, MAX_BUDGET_KEYS, ModelError};

/// Schema of the model budget table, migration step 13: one row per tenant and
/// route. A count is a `u64` kept bit for bit in SQLite's signed integer, so a
/// usage a gateway inflates is still counted whole.
pub(super) const BUDGET_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS model_budgets(tenant TEXT NOT NULL, \
    route TEXT NOT NULL, spent_tokens INTEGER NOT NULL, spent_micros INTEGER NOT NULL, \
    pending_tokens INTEGER NOT NULL, pending_micros INTEGER NOT NULL, PRIMARY KEY (tenant, route));";

/// A store refusal as the model client's refusal: the call is not admitted.
fn unavailable(cause: impl Display) -> ModelError {
    ModelError::BudgetUnavailable {
        reason: cause.to_string(),
    }
}

/// Column `index` of `row` as the count it was written from. A value that is not
/// an integer is refused, never read as zero.
fn count(row: &Row<'_>, index: usize) -> rusqlite::Result<u64> {
    Ok(row.get::<_, i64>(index)?.cast_unsigned())
}

/// The budget the row holds.
fn budget(row: &Row<'_>) -> rusqlite::Result<Budget> {
    Ok(Budget {
        spent_tokens: count(row, 0)?,
        spent_micros: count(row, 1)?,
        pending_tokens: count(row, 2)?,
        pending_micros: count(row, 3)?,
    })
}

/// The tenant's budget for `route`, empty when no row holds it yet. A tenant
/// already holding its bound of routes opens no more.
fn held(step: &Transaction<'_>, tenant: &str, route: &str) -> Result<Budget, ModelError> {
    let row = step
        .query_row(
            "SELECT spent_tokens, spent_micros, pending_tokens, pending_micros \
             FROM model_budgets WHERE tenant = ?1 AND route = ?2",
            rusqlite::params![tenant, route],
            budget,
        )
        .optional()
        .map_err(unavailable)?;
    if let Some(usage) = row {
        return Ok(usage);
    }
    let keys = step
        .query_row(
            "SELECT COUNT(*) FROM model_budgets WHERE tenant = ?1",
            rusqlite::params![tenant],
            |counted| count(counted, 0),
        )
        .map_err(unavailable)?;
    if usize::try_from(keys).map_err(unavailable)? >= MAX_BUDGET_KEYS {
        return Err(ModelError::LimiterFull {
            limit: MAX_BUDGET_KEYS,
        });
    }
    Ok(Budget::default())
}

impl Book for Mutex<Ledger> {
    /// One immediate transaction: another process's update waits on the store, so
    /// no two doors admit from one reading. A refused change writes nothing.
    fn update(&self, tenant: &str, route: &str, change: Change<'_>) -> Result<(), ModelError> {
        let ledger = self.lock().map_err(unavailable)?;
        let step = Transaction::new_unchecked(&ledger.conn, TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let next = change(held(&step, tenant, route)?)?;
        step.execute(
            "INSERT INTO model_budgets \
             (tenant, route, spent_tokens, spent_micros, pending_tokens, pending_micros) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT (tenant, route) DO UPDATE SET spent_tokens = ?3, spent_micros = ?4, \
             pending_tokens = ?5, pending_micros = ?6",
            rusqlite::params![
                tenant,
                route,
                next.spent_tokens.cast_signed(),
                next.spent_micros.cast_signed(),
                next.pending_tokens.cast_signed(),
                next.pending_micros.cast_signed()
            ],
        )
        .map_err(unavailable)?;
        step.commit().map_err(unavailable)
    }
}

#[cfg(all(test, unix))]
#[path = "ledger_budgets_tests.rs"]
mod tests;
