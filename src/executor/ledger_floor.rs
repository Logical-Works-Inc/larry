//! The proof floor of each tenant's repository roots (larry#711, ADR 0215): the policy row a
//! delegated run is sealed against.

use std::fs;
use std::path::Path;

use lgwks_deps::storefront::rusqlite;

use super::{ExecError, Ledger};
use crate::executor::proof::Floor;

/// Schema of the per-tenant, per-root proof floor, ledger step 19.
pub(super) const FLOOR_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS proof_floors(tenant TEXT NOT NULL, \
    root TEXT NOT NULL CHECK (length(root) <= 4096), \
    mutants_per_100 INTEGER NOT NULL CHECK (mutants_per_100 BETWEEN 0 AND 1000), \
    killed_percent INTEGER NOT NULL CHECK (killed_percent BETWEEN 0 AND 100), \
    journeys INTEGER NOT NULL CHECK (journeys BETWEEN 0 AND 16), PRIMARY KEY(tenant, root));";

/// Maximum floors one tenant may hold.
const MAX_FLOORS: usize = 64;
/// SQLite representation of the floor bound.
const MAX_FLOORS_SQL: i64 = 64;

impl Ledger {
    /// Sets the floor of the canonical directory `root` for `tenant`, replacing an earlier one.
    /// A new root past the 64th writes nothing.
    ///
    /// # Errors
    ///
    /// A relative or unreadable root, [`ExecError::FloorLimit`] at the bound, and the store.
    pub(crate) fn set_proof_floor(
        &self,
        tenant: &str,
        root: &Path,
        floor: Floor,
    ) -> Result<(), ExecError> {
        if !root.is_absolute() {
            return Err(ExecError::RelativeRepoRoot {
                repo: root.display().to_string(),
            });
        }
        let canonical = fs::canonicalize(root).map_err(|cause| ExecError::RepoRoot {
            repo: root.to_path_buf(),
            cause,
        })?;
        let (mutants, killed, journeys) = floor.parts();
        let stored = |number: u64| i64::try_from(number).map_err(ExecError::Range);
        let written = self
            .conn
            .execute(
                "INSERT INTO proof_floors (tenant, root, mutants_per_100, killed_percent, journeys) \
                 SELECT ?1, ?2, ?3, ?4, ?5 \
                 WHERE EXISTS (SELECT 1 FROM proof_floors WHERE tenant = ?1 AND root = ?2) \
                 OR (SELECT COUNT(*) FROM proof_floors WHERE tenant = ?1) < ?6 \
                 ON CONFLICT (tenant, root) DO UPDATE SET mutants_per_100 = excluded.mutants_per_100, \
                 killed_percent = excluded.killed_percent, journeys = excluded.journeys",
                rusqlite::params![
                    tenant,
                    canonical.to_string_lossy(),
                    stored(mutants)?,
                    stored(killed)?,
                    stored(journeys)?,
                    MAX_FLOORS_SQL
                ],
            )
            .map_err(ExecError::Sql)?;
        if written == 0 {
            return Err(ExecError::FloorLimit { limit: MAX_FLOORS });
        }
        Ok(())
    }

    /// The floor that binds `tenant`'s run in the canonical repository `repo`: the one set on
    /// the deepest root holding it, or `None` when no root does.
    ///
    /// # Errors
    ///
    /// The store, and a row holding numbers no floor takes.
    pub(crate) fn proof_floor(
        &self,
        tenant: &str,
        repo: &Path,
    ) -> Result<Option<Floor>, ExecError> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT root, mutants_per_100, killed_percent, journeys FROM proof_floors \
                 WHERE tenant = ?1 ORDER BY root LIMIT ?2",
            )
            .map_err(ExecError::Sql)?;
        let rows = statement
            .query_map(rusqlite::params![tenant, MAX_FLOORS_SQL], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    [row.get::<_, i64>(1)?, row.get(2)?, row.get(3)?],
                ))
            })
            .map_err(ExecError::Sql)?
            .collect::<Result<Vec<(String, [i64; 3])>, rusqlite::Error>>()
            .map_err(ExecError::Sql)?;
        let Some(&(_, [mutants, killed, journeys])) = rows
            .iter()
            .filter(|row| repo.starts_with(Path::new(&row.0)))
            .max_by_key(|row| Path::new(&row.0).components().count())
        else {
            return Ok(None);
        };
        let number = |stored: i64| u64::try_from(stored).map_err(ExecError::Range);
        Floor::new(number(mutants)?, number(killed)?, number(journeys)?)
            .map(Some)
            .map_err(ExecError::Floor)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{ExecError, Floor, Ledger, MAX_FLOORS};

    /// The deepest root binds, another tenant sees nothing, a set root is replaced at the
    /// bound while a new one past it writes nothing (larry#711).
    #[test]
    fn sim_the_deepest_root_binds_and_the_bound_holds() -> Result<(), Box<dyn std::error::Error>> {
        let state = crate::executor::sim_tree::scratch("larry-floor-state")?;
        let roots = crate::executor::sim_tree::scratch("larry-floor-roots")?;
        let ledger = Ledger::open(&state)?;
        let inner = roots.join("a/b");
        std::fs::create_dir_all(&inner)?;
        let wide = Floor::new(1, 2, 3)?;
        let deep = Floor::new(4, 5, 6)?;
        ledger.set_proof_floor("t", &roots.join("a"), wide)?;
        ledger.set_proof_floor("t", &inner, deep)?;
        assert_eq!(ledger.proof_floor("t", &inner.join("c"))?, Some(deep));
        assert_eq!(ledger.proof_floor("t", &roots.join("a/x"))?, Some(wide));
        assert_eq!(ledger.proof_floor("t", &roots.join("ab"))?, None);
        assert_eq!(ledger.proof_floor("u", &inner)?, None);
        for index in 2..MAX_FLOORS {
            let root = roots.join(format!("r{index}"));
            std::fs::create_dir_all(&root)?;
            ledger.set_proof_floor("t", &root, wide)?;
        }
        assert!(matches!(
            ledger.set_proof_floor("t", &roots, wide),
            Err(ExecError::FloorLimit { limit: MAX_FLOORS })
        ));
        assert_eq!(ledger.proof_floor("t", &roots.join("z"))?, None);
        ledger.set_proof_floor("t", &inner, wide)?;
        assert_eq!(ledger.proof_floor("t", &inner)?, Some(wide));
        assert!(matches!(
            ledger.set_proof_floor("t", std::path::Path::new("rel"), wide),
            Err(ExecError::RelativeRepoRoot { .. })
        ));
        Ok(())
    }
}
