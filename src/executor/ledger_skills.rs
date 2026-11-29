//! The skills a tenant turned off (larry#795): one `skills_off` row per name. The
//! ledger owns the SQL; [`crate::executor::skills`] owns what a name stands for.

use std::collections::BTreeSet;

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension as _};

use super::Ledger;
use crate::executor::ExecError;

/// Schema of the skills turned off, migration step 21 (larry#795).
pub(super) const SKILLS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS skills_off(tenant TEXT NOT NULL, \
    name TEXT NOT NULL, PRIMARY KEY(tenant, name));";

impl Ledger {
    /// Turns `name` off for `tenant`; `false` when the tenant already holds `cap`
    /// other names off. The count is judged in the statement that writes, so
    /// writers racing at the bound never pass it.
    pub(crate) fn turn_skill_off(
        &self,
        tenant: &str,
        name: &str,
        cap: u32,
    ) -> Result<bool, ExecError> {
        self.conn
            .execute(
                "INSERT INTO skills_off (tenant, name) SELECT ?1, ?2 \
                 WHERE (SELECT COUNT(*) FROM skills_off WHERE tenant = ?1) < ?3 \
                 ON CONFLICT (tenant, name) DO NOTHING",
                rusqlite::params![tenant, name, i64::from(cap)],
            )
            .map_err(ExecError::Sql)?;
        let held = self
            .conn
            .query_row(
                "SELECT 1 FROM skills_off WHERE tenant = ?1 AND name = ?2",
                rusqlite::params![tenant, name],
                |_row| Ok(()),
            )
            .optional()
            .map_err(ExecError::Sql)?;
        Ok(held.is_some())
    }

    /// Turns `name` on for `tenant`; `false` when it was not off.
    pub(crate) fn turn_skill_on(&self, tenant: &str, name: &str) -> Result<bool, ExecError> {
        let removed = self
            .conn
            .execute(
                "DELETE FROM skills_off WHERE tenant = ?1 AND name = ?2",
                rusqlite::params![tenant, name],
            )
            .map_err(ExecError::Sql)?;
        Ok(removed > 0)
    }

    /// The names `tenant` holds off.
    pub(crate) fn skills_off(&self, tenant: &str) -> Result<BTreeSet<String>, ExecError> {
        let mut statement = self
            .conn
            .prepare("SELECT name FROM skills_off WHERE tenant = ?1")
            .map_err(ExecError::Sql)?;
        let mapped = statement
            .query_map(rusqlite::params![tenant], |row| row.get::<_, String>(0))
            .map_err(ExecError::Sql)?;
        mapped
            .collect::<Result<BTreeSet<String>, rusqlite::Error>>()
            .map_err(ExecError::Sql)
    }
}
