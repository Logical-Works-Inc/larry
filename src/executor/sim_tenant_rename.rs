//! Seeded simulations of the tenant on every row an upgrade or a run writes (larry#211):
//! the one-time rename of what an old binary filed under its path tenant, and the tenant
//! each live group row names. Sources: CWE-665 (a state moved only in part), CWE-639
//! (a record under another tenant's key).

use lgwks_deps::storefront::rusqlite;
use lgwks_std::process::ProcessIdentity;
use lgwks_std::seeded::Seeded;

use super::TestResult;
use crate::executor::identity::legacy_tenant_of;
use crate::executor::{Ledger, sim_tree};

/// The three families an old binary filed under its path tenant, one line per row: the
/// policy, the roots, and each route with its default flag and its prompt template.
const FILED: [&str; 3] = [
    "SELECT scopes FROM tenant_policies WHERE tenant = ?1",
    "SELECT root FROM tenant_repo_roots WHERE tenant = ?1 ORDER BY root",
    "SELECT r.id || ' ' || r.model || ' ' || r.is_default || ' ' || COALESCE(p.prompt, '-') \
     FROM routes r LEFT JOIN route_prompts p ON p.tenant = r.tenant AND p.id = r.id \
     WHERE r.tenant = ?1 ORDER BY r.id",
];

/// The text column `query` answers for `tenant`.
fn column(ledger: &Ledger, query: &str, tenant: &str) -> Result<Vec<String>, rusqlite::Error> {
    let mut statement = ledger.conn.prepare(query)?;
    statement.query_map([tenant], |row| row.get(0))?.collect()
}

/// Every family [`FILED`] reads for `tenant`.
fn filed(ledger: &Ledger, tenant: &str) -> Result<Vec<Vec<String>>, rusqlite::Error> {
    FILED
        .iter()
        .map(|query| column(ledger, query, tenant))
        .collect()
}

/// Files `family` under `tenant` as a binary that knew that tenant did. Every row's text
/// carries `word`, so an old row and a newer one never read alike, and the ids collide.
fn file_family(
    ledger: &Ledger,
    family: usize,
    tenant: &str,
    word: &str,
    rng: &mut Seeded,
) -> TestResult {
    let rows = rng.below(3)?.saturating_add(1);
    match family {
        0 => {
            ledger.conn.execute(
                "INSERT INTO tenant_policies (tenant, scopes) VALUES (?1, ?2)",
                [tenant, word],
            )?;
        }
        1 => {
            for index in 0..rows {
                ledger.conn.execute(
                    "INSERT INTO tenant_repo_roots (tenant, root) VALUES (?1, ?2)",
                    [tenant, &format!("/{word}/{index}")],
                )?;
            }
        }
        _ => {
            for index in 0..rows {
                let id = format!("r{index}");
                ledger.conn.execute(
                    "INSERT INTO routes (tenant, id, kind, base_url, key_env, model, \
                     request_bytes, describe, is_default) VALUES (?1, ?2, 'openai-chat', \
                     'https://gateway.test', 'LARRY_KEY_X', ?3, 1024, '', ?4)",
                    rusqlite::params![tenant, id, word, index == 0],
                )?;
                if index == 0 || rng.below(2)? == 0 {
                    ledger.conn.execute(
                        "INSERT INTO route_prompts (tenant, id, prompt) VALUES (?1, ?2, ?3)",
                        [tenant, &id, &format!("{word} prompt")],
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// The one-time rename: for every seed, a store an old binary filed under its path tenant,
/// some of whose families were filed again under the drawn tenant through another spelling,
/// opens; each family moves whole, a prompt with its route, only onto a tenant that holds
/// none of it, and a second open changes nothing.
#[test]
fn sim_a_legacy_rename_moves_each_family_whole_or_not_at_all() -> TestResult {
    for seed in 0..64_u64 {
        let mut rng = Seeded::from_seed(seed);
        let dir = sim_tree::scratch("larry-tenant-rename")?;
        let legacy = lgwks_std::hex::encode(legacy_tenant_of(&dir)?.as_bytes());
        let ledger = Ledger::open(&dir)?;
        let drawn = lgwks_std::hex::encode(ledger.dir_tenant(&dir)?.as_bytes());
        let newer = [seed & 1 != 0, seed & 2 != 0, seed & 4 != 0];
        // Some stores never held a family, so an absent one must not end the rename.
        let older = [seed & 8 == 0, seed & 16 == 0, seed & 32 == 0];
        for (family, (had, again)) in older.into_iter().zip(newer).enumerate() {
            if had {
                file_family(&ledger, family, &legacy, "old", &mut rng)?;
            }
            if again {
                file_family(&ledger, family, &drawn, "new", &mut rng)?;
            }
        }
        let old = filed(&ledger, &legacy)?;
        let new = filed(&ledger, &drawn)?;
        drop(ledger);

        let (kept, left): (Vec<_>, Vec<_>) = newer
            .into_iter()
            .zip(old.into_iter().zip(new))
            .map(|(again, (before, since))| {
                if again {
                    (since, before)
                } else {
                    (before, Vec::new())
                }
            })
            .unzip();
        for open in 0..2 {
            let reopened = Ledger::open(&dir)?;
            assert_eq!(filed(&reopened, &drawn)?, kept, "seed {seed}, open {open}");
            assert_eq!(filed(&reopened, &legacy)?, left, "seed {seed}, open {open}");
            for tenant in [&drawn, &legacy] {
                let orphans = column(
                    &reopened,
                    "SELECT id FROM route_prompts AS p WHERE tenant = ?1 AND NOT EXISTS \
                     (SELECT 1 FROM routes AS r WHERE r.tenant = p.tenant AND r.id = p.id)",
                    tenant,
                )?;
                assert!(orphans.is_empty(), "seed {seed}: {orphans:?}");
            }
        }
    }
    Ok(())
}

/// Every live group row names the tenant whose task started it, however the tenants of one
/// store interleave (larry#781).
#[test]
fn sim_each_live_group_row_carries_its_tenant() -> TestResult {
    let start = if cfg!(target_os = "linux") {
        "proc:x:1"
    } else {
        "kinfo:1.000000"
    };
    for seed in 0..32_u64 {
        let mut rng = Seeded::from_seed(seed);
        let dir = sim_tree::scratch("larry-tenant-groups")?;
        let ledger = Ledger::open(&dir)?;
        let mut model = Vec::new();
        for index in 0..8_i32 {
            let tenant = format!("tenant-{}", rng.below(3)?);
            let task = format!("task-{index}");
            let identity = ProcessIdentity::new(index.saturating_add(1_000_000), start)?;
            ledger.insert(&tenant, &task, &identity)?;
            model.push((task, tenant));
        }
        let mut statement = ledger
            .conn
            .prepare("SELECT task_id, tenant FROM live_groups ORDER BY task_id")?;
        let stored = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<(String, String)>, rusqlite::Error>>()?;
        assert_eq!(stored, model, "seed {seed}");
    }
    Ok(())
}
