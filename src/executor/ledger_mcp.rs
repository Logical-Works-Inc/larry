//! The MCP servers a tenant added (larry#685): one `mcp_servers` row per name,
//! holding the command that starts it. The ledger owns the SQL and the row shape;
//! [`crate::executor::mcp_servers`] owns what a row may say.

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension as _};

use super::Ledger;
use crate::executor::ExecError;

/// Schema of the added MCP servers, migration step 15 (larry#685).
pub(super) const MCP_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS mcp_servers(tenant TEXT NOT NULL, \
    name TEXT NOT NULL, argv TEXT NOT NULL, PRIMARY KEY(tenant, name));";

/// What adding a server came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Added {
    /// The row was written.
    Written,
    /// The tenant already has a server of that name.
    NameInUse,
    /// The tenant already holds as many servers as it may.
    Full,
}

impl Ledger {
    /// Adds `tenant`'s server `name` with its command `argv` as JSON text. The count is
    /// judged in the statement that writes, so adds racing at `cap` never both land.
    pub(crate) fn add_mcp_server(
        &self,
        tenant: &str,
        name: &str,
        argv: &str,
        cap: u32,
    ) -> Result<Added, ExecError> {
        let written = self
            .conn
            .execute(
                "INSERT INTO mcp_servers (tenant, name, argv) SELECT ?1, ?2, ?3 \
                 WHERE (SELECT COUNT(*) FROM mcp_servers WHERE tenant = ?1) < ?4 \
                 ON CONFLICT (tenant, name) DO NOTHING",
                rusqlite::params![tenant, name, argv, i64::from(cap)],
            )
            .map_err(ExecError::Sql)?;
        if written > 0 {
            return Ok(Added::Written);
        }
        let held = self
            .conn
            .query_row(
                "SELECT 1 FROM mcp_servers WHERE tenant = ?1 AND name = ?2",
                rusqlite::params![tenant, name],
                |_row| Ok(()),
            )
            .optional()
            .map_err(ExecError::Sql)?;
        Ok(match held {
            Some(()) => Added::NameInUse,
            None => Added::Full,
        })
    }

    /// `tenant`'s servers as (name, argv JSON text), in name order, at most `limit`.
    pub(crate) fn mcp_servers(
        &self,
        tenant: &str,
        limit: u32,
    ) -> Result<Vec<(String, String)>, ExecError> {
        let mut statement = self
            .conn
            .prepare("SELECT name, argv FROM mcp_servers WHERE tenant = ?1 ORDER BY name LIMIT ?2")
            .map_err(ExecError::Sql)?;
        let mapped = statement
            .query_map(rusqlite::params![tenant, i64::from(limit)], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(ExecError::Sql)?;
        mapped
            .collect::<Result<Vec<(String, String)>, rusqlite::Error>>()
            .map_err(ExecError::Sql)
    }

    /// Removes `tenant`'s server `name`; `false` when it had none.
    pub(crate) fn remove_mcp_server(&self, tenant: &str, name: &str) -> Result<bool, ExecError> {
        let removed = self
            .conn
            .execute(
                "DELETE FROM mcp_servers WHERE tenant = ?1 AND name = ?2",
                rusqlite::params![tenant, name],
            )
            .map_err(ExecError::Sql)?;
        Ok(removed > 0)
    }
}
