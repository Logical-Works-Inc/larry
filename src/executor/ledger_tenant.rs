//! The tenant a call runs as, and the stored tenant of one state directory
//! (larry#211). Each tenant's receipt keys are `ledger_receipts`.
//!
//! The store keeps one `dir_tenant` row: the default tenant, drawn once from OS
//! entropy and never derived from a path, so moving the directory keeps every
//! tenant id. What an old binary filed under its path-derived tenant is renamed
//! onto the drawn one. `LARRY_TENANT` selects a named tenant, derived from the
//! name alone, so two tenants share one state directory and each seals under
//! its own key.

use crate::contracts::ids::TenantId;
use lgwks_deps::storefront::rusqlite::{self, OptionalExtension, Transaction, TransactionBehavior};

use super::Ledger;
use crate::executor::ExecError;
use crate::executor::identity::{legacy_tenant_of, named_tenant};

/// Step 9 (8 to 9, larry#211 part B): the tenant key tables for per-tenant
/// receipt keys and the stored default tenant. Additive only: the old global
/// `receipt_key` row is carried into `receipt_keys` under the empty placeholder,
/// and [`Ledger::backfill_tenant`] renames it to the resolved tenant right
/// after the migrate commits. Reports and live groups keep their shape here;
/// their tenant columns land in part C. Every statement runs once: the version
/// gate repeats nothing, and a crash rolls the whole step back for the next
/// open to replay.
pub(super) const STEP_TEN: &str = "CREATE TABLE IF NOT EXISTS dir_tenant(id INTEGER PRIMARY KEY CHECK (id = 1), \
    tenant TEXT NOT NULL CHECK (length(tenant) = 32)); \
    CREATE TABLE IF NOT EXISTS receipt_keys(tenant TEXT NOT NULL, \
    key_id INTEGER NOT NULL CHECK (key_id >= 1), seed BLOB NOT NULL CHECK (length(seed) = 32), \
    PRIMARY KEY(tenant, key_id)); \
    INSERT OR IGNORE INTO receipt_keys(tenant, key_id, seed) SELECT '', 1, seed FROM receipt_key;";

/// The empty tenant placeholder step 8 files old rows under before the rename.
const UNCLAIMED: &str = "";

/// The families an old binary filed under its path-derived tenant: the table that says
/// whether a tenant holds one, and the table whose rows move beside it.
const FILED_BY_PATH: [(&str, Option<&str>); 3] = [
    ("tenant_policies", None),
    ("tenant_repo_roots", None),
    ("routes", Some("route_prompts")),
];

/// Whether `tenant` has a row in `table`.
fn holds(store: &rusqlite::Connection, table: &str, tenant: &str) -> Result<bool, ExecError> {
    store
        .query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE tenant = ?1)"),
            rusqlite::params![tenant],
            |row| row.get(0),
        )
        .map_err(ExecError::Sql)
}

impl Ledger {
    /// The store's default tenant: the stored row, drawn once from OS entropy
    /// by the first opener and never derived from a path, so one directory is
    /// one tenant whatever the spelling and a move keeps its id (larry#211).
    /// Executors racing on a fresh store each draw, and `INSERT OR IGNORE`
    /// keeps the first; every racer then reads that row back. Rows an old
    /// binary filed under its path-derived tenant are renamed onto the stored
    /// one, so surviving config keeps working; keyed run ids minted before the
    /// migration map anew, so one in-flight retry may run again.
    pub(crate) fn dir_tenant(&self, state: &std::path::Path) -> Result<TenantId, ExecError> {
        if self.stored_dir_tenant()?.is_none() {
            let drawn = lgwks_std::random::bytes::<16>().map_err(ExecError::Entropy)?;
            let drawn = TenantId::from_bytes(drawn).map_err(ExecError::Identifier)?;
            self.conn
                .execute(
                    "INSERT OR IGNORE INTO dir_tenant (id, tenant) VALUES (1, ?1)",
                    rusqlite::params![lgwks_std::hex::encode(drawn.as_bytes())],
                )
                .map_err(ExecError::Sql)?;
        }
        let pinned = self.stored_dir_tenant()?.ok_or(ExecError::KeyMissing)?;
        self.rekey_legacy(state, &lgwks_std::hex::encode(pinned.as_bytes()))?;
        Ok(pinned)
    }

    /// Renames what an old binary filed under its path-derived tenant onto the
    /// stored one, each family whole in one immediate transaction, and only onto
    /// a tenant that holds no row of it: a row filed under the stored tenant
    /// since is the newer answer, so the old rows stay, read by nobody. An open
    /// with nothing to move writes nothing (larry#805).
    fn rekey_legacy(&self, state: &std::path::Path, pinned: &str) -> Result<(), ExecError> {
        let legacy = lgwks_std::hex::encode(legacy_tenant_of(state)?.as_bytes());
        for (table, beside) in FILED_BY_PATH {
            if !holds(&self.conn, table, &legacy)? {
                continue;
            }
            let moving = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
                .map_err(ExecError::Sql)?;
            // Judged inside the transaction: another open may have just moved them.
            if holds(&moving, table, pinned)? {
                continue;
            }
            for moved in std::iter::once(table).chain(beside) {
                moving
                    .execute(
                        &format!("UPDATE {moved} SET tenant = ?1 WHERE tenant = ?2"),
                        rusqlite::params![pinned, legacy],
                    )
                    .map_err(ExecError::Sql)?;
            }
            moving.commit().map_err(ExecError::Sql)?;
        }
        Ok(())
    }

    /// The stored default tenant, if a row exists; a row whose text is not 32
    /// hex characters of a tenant is damage.
    fn stored_dir_tenant(&self) -> Result<Option<TenantId>, ExecError> {
        let row = self
            .conn
            .query_row("SELECT tenant FROM dir_tenant WHERE id = 1", [], |row| {
                row.get::<_, String>(0)
            })
            .optional()
            .map_err(ExecError::Sql)?;
        row.map(|text| {
            let mut bytes = [0_u8; 16];
            lgwks_std::hex::decode_into(&text, &mut bytes).map_err(ExecError::BadTenantId)?;
            TenantId::from_bytes(bytes).map_err(ExecError::Identifier)
        })
        .transpose()
    }

    /// Renames step 9's placeholder tenant to the resolved one: the carried key
    /// row joins the tenant that owns it. Runs on every open; only placeholder
    /// rows move, so a replay renames nothing. Reports and live groups keep
    /// their shape in part B; their tenant rename lands in part C.
    pub(crate) fn backfill_tenant(&self, tenant: &str) -> Result<(), ExecError> {
        self.conn
            .execute(
                "UPDATE receipt_keys SET tenant = ?1 WHERE tenant = ?2",
                rusqlite::params![tenant, UNCLAIMED],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }

    /// Opens the store under `state` for the tenant this call runs as.
    /// `LARRY_TENANT` is judged before the store opens, so a refused name
    /// creates and changes nothing (larry#480).
    pub(crate) fn open_selected(
        state: &std::path::Path,
        read: &impl Fn(&str) -> Option<String>,
    ) -> Result<(Ledger, TenantId, String), ExecError> {
        Self::open_selected_on(None, state, read)
    }

    /// [`Ledger::open_selected`], served from `shelves` when there are any (larry#910).
    pub(crate) fn open_selected_on(
        shelves: Option<&super::Shelves>,
        state: &std::path::Path,
        read: &impl Fn(&str) -> Option<String>,
    ) -> Result<(Ledger, TenantId, String), ExecError> {
        let named = named_selection(read)?;
        let ledger = match shelves {
            Some(shelves) => Ledger::open_shelved(shelves, state)?,
            None => Ledger::open(state)?,
        };
        let (tenant, text) = ledger.tenant_or_default(state, named)?;
        Ok((ledger, tenant, text))
    }

    /// The tenant this call runs as: `LARRY_TENANT` when it names one, else the
    /// store's default. An empty variable is unset, like every other `LARRY_*`
    /// one. Returns the id and the hex every row carries.
    pub(crate) fn selected_tenant(
        &self,
        state: &std::path::Path,
        read: &impl Fn(&str) -> Option<String>,
    ) -> Result<(TenantId, String), ExecError> {
        self.tenant_or_default(state, named_selection(read)?)
    }

    /// `named` when there is one, else the store's default, with its row text.
    fn tenant_or_default(
        &self,
        state: &std::path::Path,
        named: Option<TenantId>,
    ) -> Result<(TenantId, String), ExecError> {
        let tenant = match named {
            Some(tenant) => tenant,
            None => self.dir_tenant(state)?,
        };
        Ok((tenant, lgwks_std::hex::encode(tenant.as_bytes())))
    }
}

/// The tenant `LARRY_TENANT` names, judged without touching the store.
fn named_selection(read: &impl Fn(&str) -> Option<String>) -> Result<Option<TenantId>, ExecError> {
    read("LARRY_TENANT")
        .filter(|value| !value.is_empty())
        .map(|name| named_tenant(&name))
        .transpose()
}

/// Seeded adversarial simulations of the tenant store: ids, keys and rotation.
#[cfg(test)]
#[path = "sim_tenant_keys.rs"]
mod sim;
