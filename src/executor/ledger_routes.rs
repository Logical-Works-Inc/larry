//! The route table of the executor ledger (larry#201): a tenant's routes, at
//! most 256, and the one default. Every statement names the tenant, so two
//! tenants sharing one store never read, replace or spend each other's rows.
//!
//! State: a route is absent or present; `put` makes it present or replaces its
//! fields (the default flag stays); `remove` makes it absent and, if it was the
//! default, leaves the tenant with none; `set_default` moves the one flag in a
//! single statement, so there is never a moment with two defaults or a default
//! naming a route that is gone. Past the bound only `remove` writes: `put`,
//! price and default check it in their own transaction and change nothing.
//!
//! A route's optional prompt template lives beside its row in `route_prompts`
//! (larry#205), keyed by the same tenant and id.

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension, Transaction, TransactionBehavior};

use super::Ledger;
use crate::executor::ExecError;
use crate::model::{Draft, Kind, MAX_ROUTES, Route, RouteError, Table};

/// Schema of the route prompt table, version 9 (larry#205): the optional
/// template a route prepends to the system turn, keyed by the same tenant and
/// id as its route. A separate table, so the routes table keeps its shape and
/// two executors opening a fresh store race only on `IF NOT EXISTS` creates.
pub(crate) const ROUTE_PROMPT_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS route_prompts(tenant TEXT NOT NULL, \
    id TEXT NOT NULL, prompt TEXT NOT NULL, PRIMARY KEY(tenant, id));";

/// Schema of the route table, version 5 (larry#201): the routes a tenant owns, at
/// most 256 each, with one default per tenant. A route holds the NAME of the
/// variable its key is read from, never the key. `temperature` and `residency`
/// are NULL when the route pins none. The DDL rides with the reads and writes,
/// as the policy schemas ride with the policy module.
pub(super) const ROUTE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS routes(tenant TEXT NOT NULL, id TEXT NOT NULL, \
    kind TEXT NOT NULL, base_url TEXT NOT NULL, key_env TEXT NOT NULL, model TEXT NOT NULL, \
    temperature REAL, request_bytes INTEGER NOT NULL, residency TEXT, describe TEXT NOT NULL, \
    is_default INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(tenant, id));";

/// Schema of the route price table, version 8 (larry#204, part of #533): the
/// versioned price table `larry route price` bumps, one revision per set beside
/// the route row. A new row carries revision 1 with no rates; only `route
/// price` writes these columns, so `route add` never does.
pub(super) const PRICE_SCHEMA: &str = "ALTER TABLE routes ADD COLUMN price_version INTEGER NOT NULL DEFAULT 1; \
    ALTER TABLE routes ADD COLUMN price_input INTEGER NOT NULL DEFAULT 0; \
    ALTER TABLE routes ADD COLUMN price_output INTEGER NOT NULL DEFAULT 0;";

/// Schema of the tenant residency policy, version 10 (larry#203): one canonical
/// comma-separated ISO code list per tenant, kept beside that tenant's routes.
pub(super) const RESIDENCY_SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS tenant_residency(tenant TEXT PRIMARY KEY, codes TEXT NOT NULL);";

/// Inserts a route, or replaces the fields of the one with this id, unless the
/// tenant holds the most routes it may and this id is new: that writes no row.
/// A replacement keeps the default flag and the price table it found: `route
/// add` names no prices, so re-adding a priced route must not wipe its table.
const UPSERT: &str = "INSERT INTO routes (tenant, id, kind, base_url, key_env, model, temperature, \
    request_bytes, residency, describe, is_default, price_version, price_input, price_output) \
    SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?12, ?13, ?14 \
    WHERE EXISTS (SELECT 1 FROM routes WHERE tenant = ?1 AND id = ?2) \
    OR (SELECT COUNT(*) FROM routes WHERE tenant = ?1) < ?11 \
    ON CONFLICT (tenant, id) DO UPDATE SET kind = excluded.kind, base_url = excluded.base_url, \
    key_env = excluded.key_env, model = excluded.model, temperature = excluded.temperature, \
    request_bytes = excluded.request_bytes, residency = excluded.residency, \
    describe = excluded.describe";

/// One stored row as the engine returned it, before its fields are checked again.
struct Stored {
    /// The route id.
    id: String,
    /// The provider kind's name.
    kind: String,
    /// The base URL.
    base_url: String,
    /// The key variable's name.
    key_env: String,
    /// The model id.
    model: String,
    /// The pinned temperature, when there is one.
    temperature: Option<f64>,
    /// The request body bound.
    request_bytes: i64,
    /// The declared residency, when there is one.
    residency: Option<String>,
    /// The capability description.
    describe: String,
    /// The price-table revision.
    price_version: i64,
    /// Prompt micro-dollars per million tokens.
    price_input: i64,
    /// Completion micro-dollars per million tokens.
    price_output: i64,
    /// 1 for the tenant's default route, else 0.
    is_default: i64,
}

impl Stored {
    /// The checked route this row holds, with the template `prompt` names, or
    /// the damage refusal naming its id.
    fn route(&self, prompt: Option<&str>) -> Result<Route, RouteError> {
        let damaged = |cause: Option<RouteError>| RouteError::Damaged {
            id: self.id.clone(),
            cause: cause.map(Box::new),
        };
        let kind = Kind::parse(&self.kind).ok_or_else(|| damaged(None))?;
        let Ok(request_bytes) = usize::try_from(self.request_bytes) else {
            return Err(damaged(Some(RouteError::BadRequestBytes)));
        };
        let Ok(version) = u32::try_from(self.price_version) else {
            return Err(damaged(None));
        };
        let Ok(input) = u64::try_from(self.price_input) else {
            return Err(damaged(Some(RouteError::BadPrice { field: "input" })));
        };
        let Ok(output) = u64::try_from(self.price_output) else {
            return Err(damaged(Some(RouteError::BadPrice { field: "output" })));
        };
        Route::stored(&Draft {
            id: &self.id,
            kind,
            base_url: &self.base_url,
            model: &self.model,
            key_env: &self.key_env,
            temperature: self.temperature,
            request_bytes: Some(request_bytes),
            residency: self.residency.as_deref(),
            prompt,
            describe: &self.describe,
        })
        .map_err(|refusal| damaged(Some(refusal)))?
        .with_price(version, input, output)
        .map_err(|refusal| damaged(Some(refusal)))
    }
}

impl Ledger {
    /// The tenant's canonical residency policy, or none when it has not set one.
    pub(crate) fn residency(&self, tenant: &str) -> Result<Option<Vec<String>>, ExecError> {
        self.conn
            .query_row(
                "SELECT codes FROM tenant_residency WHERE tenant = ?1",
                rusqlite::params![tenant],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(ExecError::Sql)
            .map(|codes| codes.map(|value| value.split(',').map(str::to_owned).collect()))
    }

    /// Stores the already checked, sorted residency codes for `tenant`.
    pub(crate) fn set_residency(&self, tenant: &str, codes: &[String]) -> Result<(), ExecError> {
        self.conn
            .execute(
                "INSERT INTO tenant_residency (tenant, codes) VALUES (?1, ?2) \
                 ON CONFLICT (tenant) DO UPDATE SET codes = excluded.codes",
                rusqlite::params![tenant, codes.join(",")],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }

    /// Clears the tenant's residency policy.
    pub(crate) fn clear_residency(&self, tenant: &str) -> Result<(), ExecError> {
        self.conn
            .execute(
                "DELETE FROM tenant_residency WHERE tenant = ?1",
                rusqlite::params![tenant],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }

    /// Stores `route` for `tenant`, replacing the fields the route names, and
    /// makes it the tenant's default when `make_default`. A replacement keeps
    /// the default flag and the price table it found. One transaction, so a
    /// crash leaves the route stored or not, and the default moved or not.
    ///
    /// # Errors
    ///
    /// [`RouteError::Overfull`] (as [`ExecError::Route`]) when the store holds
    /// more rows for the tenant than it may; [`RouteError::TableFull`] when it
    /// holds 256 routes and this id is new; [`ExecError::Sql`] otherwise. Each
    /// refusal writes nothing.
    pub(crate) fn put_route(
        &self,
        tenant: &str,
        route: &Route,
        make_default: bool,
    ) -> Result<(), ExecError> {
        let Ok(bytes) = i64::try_from(route.request_bytes()) else {
            return Err(ExecError::Route(RouteError::BadRequestBytes));
        };
        let version = i64::from(route.price_version());
        // No `route price` input reaches the output arm uncaught: the grammar
        // caps a rate at 10^10 micro-dollars, which always fits an `i64`. Each
        // check stays typed (never a panic) for direct `u64` callers, and names
        // the rate that failed it.
        let Ok(input) = i64::try_from(route.price_input()) else {
            return Err(ExecError::Route(RouteError::BadPrice { field: "input" }));
        };
        let Ok(output) = i64::try_from(route.price_output()) else {
            return Err(ExecError::Route(RouteError::BadPrice { field: "output" }));
        };
        let step = self.bounded_step(tenant)?;
        let written = step
            .execute(
                UPSERT,
                rusqlite::params![
                    tenant,
                    route.id(),
                    route.kind().name(),
                    route.base_url(),
                    route.key_env(),
                    route.model(),
                    route.temperature(),
                    bytes,
                    route.residency(),
                    route.describe(),
                    i64::from(MAX_ROUTES),
                    version,
                    input,
                    output
                ],
            )
            .map_err(ExecError::Sql)?;
        if written == 0 {
            return Err(ExecError::Route(RouteError::TableFull {
                limit: usize::from(MAX_ROUTES),
            }));
        }
        match route.prompt() {
            Some(template) => {
                step.execute(
                    "INSERT INTO route_prompts (tenant, id, prompt) VALUES (?1, ?2, ?3) \
                     ON CONFLICT (tenant, id) DO UPDATE SET prompt = excluded.prompt",
                    rusqlite::params![tenant, route.id(), template],
                )
                .map_err(ExecError::Sql)?;
            }
            None => {
                step.execute(
                    "DELETE FROM route_prompts WHERE tenant = ?1 AND id = ?2",
                    rusqlite::params![tenant, route.id()],
                )
                .map_err(ExecError::Sql)?;
            }
        }
        if make_default {
            step.execute(
                "UPDATE routes SET is_default = (id = ?2) WHERE tenant = ?1",
                rusqlite::params![tenant, route.id()],
            )
            .map_err(ExecError::Sql)?;
        }
        step.commit().map_err(ExecError::Sql)
    }

    /// Every route `tenant` holds, ordered by id, and its default.
    ///
    /// # Errors
    ///
    /// [`RouteError::Overfull`] (as [`ExecError::Route`]) when the store holds
    /// more rows for the tenant than it may, before any row or prompt is judged
    /// (larry#518); [`RouteError::Damaged`] naming a stored row that fails
    /// validation (a key variable outside `LARRY_KEY_*` included) or a second
    /// default; [`ExecError::Sql`] otherwise.
    pub(crate) fn routes(&self, tenant: &str) -> Result<Table, ExecError> {
        // One read transaction, so the bound, the rows and the prompts are one state.
        let snapshot = Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred)
            .map_err(ExecError::Sql)?;
        let table = self.table(tenant)?;
        snapshot.commit().map_err(ExecError::Sql)?;
        Ok(table)
    }

    /// [`Ledger::routes`] inside the transaction its caller holds.
    fn table(&self, tenant: &str) -> Result<Table, ExecError> {
        self.within_bound(tenant)?;
        let stored_rows = self.stored(tenant)?;
        let prompts = self.prompts(tenant)?;
        let mut routes = Vec::new();
        let mut default: Option<String> = None;
        for stored in stored_rows {
            let route = stored
                .route(prompts.get(&stored.id).map(String::as_str))
                .map_err(ExecError::Route)?;
            match stored.is_default {
                0 => {}
                1 if default.is_none() => default = Some(stored.id),
                _ => {
                    return Err(ExecError::Route(RouteError::Damaged {
                        id: stored.id,
                        cause: None,
                    }));
                }
            }
            routes.push(route);
        }
        Ok(Table::new(routes, default))
    }

    /// The one owner of the bound: [`RouteError::Overfull`] when the store holds
    /// more rows for `tenant` than it may, naming the count and the first id past
    /// the bound, with no other field of any row read (larry#518, larry#671).
    fn within_bound(&self, tenant: &str) -> Result<(), ExecError> {
        let past = self
            .conn
            .query_row(
                "SELECT id, COUNT(*) OVER () FROM routes WHERE tenant = ?1 \
                 ORDER BY id LIMIT 1 OFFSET ?2",
                rusqlite::params![tenant, i64::from(MAX_ROUTES)],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(ExecError::Sql)?;
        match past {
            None => Ok(()),
            Some((id, held)) => Err(ExecError::Route(RouteError::Overfull {
                stored: held.unsigned_abs(),
                limit: usize::from(MAX_ROUTES),
                id,
            })),
        }
    }

    /// An immediate transaction over a tenant within the bound: every write of a
    /// route row but `remove` starts here, and one dropped before its commit
    /// writes nothing (larry#671).
    fn bounded_step(&self, tenant: &str) -> Result<Transaction<'_>, ExecError> {
        let step = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(ExecError::Sql)?;
        self.within_bound(tenant)?;
        Ok(step)
    }

    /// `tenant`'s rows as stored, ordered by id, at most the bound.
    fn stored(&self, tenant: &str) -> Result<Vec<Stored>, ExecError> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT id, kind, base_url, key_env, model, temperature, request_bytes, \
                 residency, describe, price_version, price_input, price_output, is_default \
                 FROM routes WHERE tenant = ?1 ORDER BY id LIMIT ?2",
            )
            .map_err(ExecError::Sql)?;
        let rows = statement
            .query_map(rusqlite::params![tenant, i64::from(MAX_ROUTES)], |row| {
                Ok(Stored {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    base_url: row.get(2)?,
                    key_env: row.get(3)?,
                    model: row.get(4)?,
                    temperature: row.get(5)?,
                    request_bytes: row.get(6)?,
                    residency: row.get(7)?,
                    describe: row.get(8)?,
                    price_version: row.get(9)?,
                    price_input: row.get(10)?,
                    price_output: row.get(11)?,
                    is_default: row.get(12)?,
                })
            })
            .map_err(ExecError::Sql)?;
        rows.collect::<Result<_, _>>().map_err(ExecError::Sql)
    }

    /// Every prompt template `tenant` holds, keyed by route id.
    fn prompts(
        &self,
        tenant: &str,
    ) -> Result<std::collections::HashMap<String, String>, ExecError> {
        let mut statement = self
            .conn
            .prepare("SELECT id, prompt FROM route_prompts WHERE tenant = ?1")
            .map_err(ExecError::Sql)?;
        let rows = statement
            .query_map(rusqlite::params![tenant], |row| {
                let id: String = row.get(0)?;
                let prompt: String = row.get(1)?;
                Ok((id, prompt))
            })
            .map_err(ExecError::Sql)?;
        let mut prompts = std::collections::HashMap::new();
        for row in rows {
            let (id, prompt) = row.map_err(ExecError::Sql)?;
            prompts.insert(id, prompt);
        }
        Ok(prompts)
    }

    /// Removes `tenant`'s route `id` and its prompt in one transaction. A removed
    /// default leaves the tenant with none. It checks no bound: removing rows is
    /// how a person brings an overfull store back (larry#518).
    ///
    /// # Errors
    ///
    /// [`RouteError::NoSuchId`] (as [`ExecError::Route`]) when the tenant has no
    /// such route; [`ExecError::Sql`] otherwise. Each refusal writes nothing.
    pub(crate) fn remove_route(&self, tenant: &str, id: &str) -> Result<(), ExecError> {
        let step = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(ExecError::Sql)?;
        let removed = step
            .execute(
                "DELETE FROM routes WHERE tenant = ?1 AND id = ?2",
                rusqlite::params![tenant, id],
            )
            .map_err(ExecError::Sql)?;
        if removed == 0 {
            return Err(ExecError::Route(RouteError::NoSuchId { id: id.to_owned() }));
        }
        step.execute(
            "DELETE FROM route_prompts WHERE tenant = ?1 AND id = ?2",
            rusqlite::params![tenant, id],
        )
        .map_err(ExecError::Sql)?;
        step.commit().map_err(ExecError::Sql)
    }

    /// Makes `id` the one default route of `tenant`, in one statement that
    /// clears the old default.
    ///
    /// # Errors
    ///
    /// [`RouteError::Overfull`] (as [`ExecError::Route`]) past the bound;
    /// [`RouteError::NoSuchId`] when the tenant has no such route;
    /// [`ExecError::Sql`] otherwise. Each refusal changes nothing.
    pub(crate) fn set_default_route(&self, tenant: &str, id: &str) -> Result<(), ExecError> {
        let step = self.bounded_step(tenant)?;
        let moved = step
            .execute(
                "UPDATE routes SET is_default = (id = ?2) WHERE tenant = ?1 \
                 AND EXISTS (SELECT 1 FROM routes WHERE tenant = ?1 AND id = ?2)",
                rusqlite::params![tenant, id],
            )
            .map_err(ExecError::Sql)?;
        if moved == 0 {
            return Err(ExecError::Route(RouteError::NoSuchId { id: id.to_owned() }));
        }
        step.commit().map_err(ExecError::Sql)
    }

    /// Sets the price table of `tenant`'s route `id` to `input` and `output`
    /// micro-dollars per million tokens, bumping its revision in the same
    /// statement, so two pricings cannot write one revision. Only `larry route
    /// price` writes these columns; `route add` never does. The priced route is
    /// read back before the commit, so the caller reads nothing after the write.
    ///
    /// # Errors
    ///
    /// [`RouteError::NoSuchId`] (as [`ExecError::Route`]) when the tenant has no
    /// such route, and every refusal of [`Ledger::routes`] over the table as
    /// priced; [`ExecError::Sql`] otherwise. Each refusal changes nothing
    /// (larry#671).
    pub(crate) fn set_route_price(
        &self,
        tenant: &str,
        id: &str,
        input: u64,
        output: u64,
    ) -> Result<Route, ExecError> {
        // No `route price` input reaches either arm uncaught: the grammar caps
        // a rate at 10^10 micro-dollars, which always fits an `i64`. Each check
        // stays typed (never a panic) for direct `u64` callers, and names the
        // rate that failed it.
        let Ok(input) = i64::try_from(input) else {
            return Err(ExecError::Route(RouteError::BadPrice { field: "input" }));
        };
        let Ok(output) = i64::try_from(output) else {
            return Err(ExecError::Route(RouteError::BadPrice { field: "output" }));
        };
        let step = self.bounded_step(tenant)?;
        step.execute(
            "UPDATE routes SET price_version = price_version + 1, price_input = ?3, \
             price_output = ?4 WHERE tenant = ?1 AND id = ?2",
            rusqlite::params![tenant, id, input, output],
        )
        .map_err(ExecError::Sql)?;
        let priced = self
            .table(tenant)?
            .lookup(Some(id))
            .cloned()
            .ok_or_else(|| ExecError::Route(RouteError::NoSuchId { id: id.to_owned() }))?;
        step.commit().map_err(ExecError::Sql)?;
        Ok(priced)
    }
}

/// The store round trip, the tenant wall, the bound and the damage refusal.
#[cfg(test)]
#[path = "ledger_routes_tests.rs"]
mod tests;
