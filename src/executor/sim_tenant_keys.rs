//! Seeded adversarial simulations of the tenant store (larry#211): ids, keys
//! and rotation. One seed drives every draw and rename; same seed, same trace.
//! Below them, the tenant's policy rows and repository roots against hostile
//! paths, damaged rows and lost tables (larry#207, larry#635).

use std::collections::BTreeSet;
use std::path::Path;

use super::super::Ledger;
use crate::contracts::authority::Scope;
use crate::contracts::error::IdError;
use crate::executor::journal_key::HostKey;
use crate::executor::{ExecError, sim_tree};
use crate::sim_error::SimError;
use lgwks_std::seeded::Seeded;

/// The host key the ledger sims derive their receipt keys under.
fn host() -> HostKey {
    HostKey::new([0x11; 32])
}

/// The environment of `state` on a host whose key file is `key`, so no test
/// reads or makes the key of the machine it runs on (larry#501).
fn environment(
    state: &Path,
    key: &Path,
) -> Result<impl Fn(&str) -> Option<String> + Clone + Send + Sync + use<>, &'static str> {
    let state = state.to_str().ok_or("a UTF-8 scratch")?.to_owned();
    let key = key.to_str().ok_or("a UTF-8 scratch")?.to_owned();
    Ok(move |name: &str| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        "PATH" => Some(String::from("/usr/bin:/bin")),
        _ => None,
    })
}

/// The tenant on every row an upgrade or a run writes.
#[path = "sim_tenant_rename.rs"]
mod rename;

/// Two tenants hold disjoint keys, rotate without crossing, and history answers
/// only its own ids.
fn tenant_round(seed: u64) -> Result<(), SimError> {
    let mut rng = Seeded::from_seed(seed);
    let dir = sim_tree::scratch("larry-tenant-keys")?;
    let ledger = Ledger::open(&dir)?;
    let tenants = ["alpha".to_owned(), format!("t-{}", rng.below(1_000_000)?)];
    let [ref alpha, ref other] = tenants;
    let mut actives = Vec::with_capacity(tenants.len());
    let host = host();
    for tenant in &tenants {
        let (id, secret) = ledger.signing_key_for(&host, tenant)?;
        if id != 1 {
            return Err(SimError::Missing("the first seal mints key id 1"));
        }
        let again = ledger.signing_key_for(&host, tenant)?;
        if again.0 != 1 || again.1.public_key() != secret.public_key() {
            return Err(SimError::Missing(
                "a second use keeps key id 1 and its secret",
            ));
        }
        let read = ledger
            .active_receipt_key(&host, tenant)?
            .ok_or(SimError::Missing("a minted key reads back"))?;
        if read.0 != 1 || read.1 != secret.public_key() {
            return Err(SimError::Missing(
                "the read-only lookup names the active key",
            ));
        }
        actives.push(secret.public_key().to_bytes());
    }
    let first = actives
        .first()
        .ok_or(SimError::Missing("two tenants draw two keys"))?;
    let second = actives
        .get(1)
        .ok_or(SimError::Missing("two tenants draw two keys"))?;
    if first == second {
        return Err(SimError::Missing("two tenants never share a key"));
    }
    let (second_id, _) = ledger.rotate_receipt_key(&host, alpha)?;
    if second_id != 2 {
        return Err(SimError::Missing("a rotation appends the next id"));
    }
    if ledger.active_receipt_key(&host, alpha)?.map(|key| key.0) != Some(2) {
        return Err(SimError::Missing("the newest id is the active one"));
    }
    // The other tenant's history is untouched by the rotation.
    if ledger.receipt_public_key(&host, other, 2)?.is_some() {
        return Err(SimError::Missing("a rotation never reaches another tenant"));
    }
    // A retry answers from the exact row its receipt names: id 1 keeps the
    // public half that sealed it, and an unminted id answers none.
    let old_key = ledger
        .receipt_public_key(&host, alpha, 1)?
        .ok_or(SimError::Missing("key id 1 stays listed"))?;
    if old_key.to_bytes() != *first {
        return Err(SimError::Missing("key id 1 keeps its public half"));
    }
    if ledger.receipt_public_key(&host, alpha, 9)?.is_some() {
        return Err(SimError::Missing("an unminted id answers none"));
    }
    Ok(())
}

/// Two tenants on one store keep disjoint keys across rotations.
#[test]
fn sim_two_tenants_hold_disjoint_keys_for_every_seed() -> Result<(), SimError> {
    for seed in 0..64_u64 {
        tenant_round(seed.wrapping_add(0x2110))?;
    }
    Ok(())
}

/// A fresh directory draws its tenant: the stored id is never the legacy
/// path-derived one, so no caller can predict it from the path (larry#211).
#[test]
fn sim_a_fresh_directory_draws_its_tenant() -> Result<(), SimError> {
    let dir = sim_tree::scratch("larry-tenant-draw")?;
    let ledger = Ledger::open(&dir)?;
    let stored = ledger.dir_tenant(&dir)?;
    let legacy = crate::executor::identity::legacy_tenant_of(&dir)?;
    if stored.as_bytes() == legacy.as_bytes() {
        return Err(SimError::Missing("a fresh directory draws, never derives"));
    }
    Ok(())
}

/// A stored default tenant that spells the nil or the max UUID is damage: it is
/// refused typed and never read as a shared identity (larry#480, CWE-20).
#[test]
fn sim_a_stored_reserved_tenant_row_is_refused_typed() -> TestResult {
    for digit in ["0", "f"] {
        let dir = sim_tree::scratch("larry-tenant-reserved")?;
        let ledger = Ledger::open(&dir)?;
        ledger.conn.execute(
            "INSERT OR REPLACE INTO dir_tenant (id, tenant) VALUES (1, ?1)",
            [digit.repeat(32)],
        )?;
        let got = ledger.dir_tenant(&dir);
        assert!(
            matches!(
                (digit, &got),
                ("0", Err(ExecError::Identifier(IdError::Nil)))
                    | ("f", Err(ExecError::Identifier(IdError::Max)))
            ),
            "{digit}: {got:?}"
        );
    }
    Ok(())
}

/// One directory through two spellings is one tenant and one worker: the
/// stored record answers every spelling, so `./state`, `/abs/state` and a
/// symlink to it never triple the budgets over one directory (larry#211).
#[test]
fn sim_one_directory_through_two_spellings_holds_one_tenant() -> Result<(), SimError> {
    let dir = sim_tree::scratch("larry-tenant-spell")?;
    let dotted = dir.join("./");
    let plain = Ledger::open(&dir)?.dir_tenant(&dir)?;
    let again = Ledger::open(&dotted)?.dir_tenant(&dotted)?;
    if plain.as_bytes() != again.as_bytes() {
        return Err(SimError::Missing(
            "one directory is one tenant whatever the spelling",
        ));
    }
    if crate::executor::identity::worker_of(&plain)?
        != crate::executor::identity::worker_of(&again)?
    {
        return Err(SimError::Missing(
            "one tenant is one worker whatever the spelling",
        ));
    }
    Ok(())
}

/// A store an old binary left rows in is renamed onto a drawn tenant: the
/// record is made once, never derived from the path, and the surviving config
/// keeps working under the new id (larry#211).
#[test]
fn sim_a_legacy_store_is_rekeyed_onto_a_drawn_tenant() -> Result<(), SimError> {
    use std::collections::BTreeSet;

    use crate::contracts::authority::Scope;

    let dir = sim_tree::scratch("larry-tenant-migrate")?;
    let legacy = crate::executor::identity::legacy_tenant_of(&dir)?;
    let legacy_hex = lgwks_std::hex::encode(legacy.as_bytes());
    let policy = [Scope::FileRead].into_iter().collect::<BTreeSet<_>>();
    {
        let ledger = Ledger::open(&dir)?;
        ledger.set_tenant_policy(&legacy_hex, &policy)?;
        ledger
            .conn
            .execute("DELETE FROM dir_tenant", [])
            .map_err(crate::executor::ExecError::Sql)?;
    }
    let reopened = Ledger::open(&dir)?;
    let stored = reopened.dir_tenant(&dir)?;
    if stored.as_bytes() == legacy.as_bytes() {
        return Err(SimError::Missing("the record is drawn, never derived"));
    }
    if reopened.tenant_policy(&lgwks_std::hex::encode(stored.as_bytes()))? != policy {
        return Err(SimError::Missing(
            "legacy rows are renamed onto the drawn tenant",
        ));
    }
    Ok(())
}

/// The stored default tenant survives a move of the state directory: the id
/// before the rename is the id after it.
#[test]
fn sim_a_stored_tenant_survives_a_move() -> Result<(), SimError> {
    let dir = sim_tree::scratch("larry-tenant-move")?;
    let before = Ledger::open(&dir)?.dir_tenant(&dir)?;
    let moved = dir.with_extension("moved-state");
    std::fs::rename(&dir, &moved)?;
    let after = Ledger::open(&moved)?.dir_tenant(&moved)?;
    let kept = before.as_bytes() == after.as_bytes()
        && lgwks_std::hex::encode(before.as_bytes()).len() == 32;
    std::fs::remove_dir_all(&moved)?;
    if !kept {
        return Err(SimError::Missing("a move kept every tenant id"));
    }
    Ok(())
}

/// A receipt key id of one is the first seal: zero is refused typed and a
/// missing member reads as one for legacy seals, so `>= one` never becomes
/// `> one` (larry#211).
#[test]
fn sim_a_receipt_key_id_boundary_keeps_one() -> Result<(), Box<dyn std::error::Error>> {
    use crate::executor::receipt::{ReceiptError, key_id_of};
    use lgwks_std::json::json;
    let one = json!({ "receipt": { "kid": 1 } });
    assert_eq!(
        key_id_of(one.to_string().as_bytes())?,
        1,
        "key id one is kept"
    );
    let legacy = json!({ "receipt": {} });
    assert_eq!(
        key_id_of(legacy.to_string().as_bytes())?,
        1,
        "legacy seals read as one"
    );
    for refused in [0, -1] {
        let body = json!({ "receipt": { "kid": refused } });
        assert!(
            matches!(
                key_id_of(body.to_string().as_bytes()),
                Err(ReceiptError::BadKeyId)
            ),
            "zero is refused typed"
        );
    }
    Ok(())
}

/// A sealed receipt carries its seal, so a retry answers from it (larry#182).
#[test]
fn sim_a_receipt_seal_is_carried() {
    use crate::executor::Report;
    use lgwks_std::seeded::Seeded;
    use lgwks_std::sign::SecretKey;
    let seed = Seeded::from_seed(3).next_u64().to_le_bytes();
    let mut full = [0_u8; 32];
    full[..8].copy_from_slice(&seed);
    let signer = SecretKey::from_seed(full);
    let body = lgwks_std::json::json!({ "task_id": "t" });
    assert!(
        Report::sealed(body, &signer, 1).carries_a_seal(),
        "a sealed receipt carries its seal"
    );
}

/// A rotated tenant verifies its old receipt by key id: the lookup finds the
/// exact id its receipt names, never the newest one (larry#211).
#[test]
fn sim_a_receipt_lookup_finds_the_named_key() -> Result<(), Box<dyn std::error::Error>> {
    use crate::executor::{Report, verify_state_report};
    let dir = sim_tree::scratch("larry-receipt-lookup")?;
    let keys = sim_tree::scratch("larry-receipt-lookup-host")?;
    let read = environment(&dir, &keys.join("host.key"))?;
    let ledger = Ledger::open(&dir)?;
    let tenant = ledger.dir_tenant(&dir)?;
    let tenant_hex = lgwks_std::hex::encode(tenant.as_bytes());
    let host = HostKey::from_env(&read, &std::fs::canonicalize(&dir)?)?;
    let (_, first) = ledger.signing_key_for(&host, &tenant_hex)?;
    let (_, second) = ledger.rotate_receipt_key(&host, &tenant_hex)?;
    assert_ne!(
        first.public_key().to_bytes(),
        second.public_key().to_bytes(),
        "rotation mints a new key"
    );
    let body = lgwks_std::json::json!({
        "task_id": "lookup-task",
        "task_digest": "lookup-digest",
        "diff": "x",
        "results": [{"argv": ["true"], "exit_code": 0, "timed_out": false}],
        "denied": [],
    });
    let sealed = Report::sealed(body, &first, 1);
    let verdict = verify_state_report(&read, sealed.bytes())?;
    assert_eq!(
        verdict.task_id(),
        "lookup-task",
        "the named key id verifies"
    );
    Ok(())
}

/// A truncated key row never lands: the store's CHECK refuses a salt, public key
/// or tag that is not 32 bytes, so no read ever sees one (CWE-732, larry#211,
/// larry#501).
#[test]
fn sim_a_truncated_key_is_refused_typed() -> Result<(), Box<dyn std::error::Error>> {
    let dir = sim_tree::scratch("larry-tenant-truncated")?;
    let ledger = Ledger::open(&dir)?;
    for columns in [
        "zeroblob(31), zeroblob(32), zeroblob(32)",
        "zeroblob(32), zeroblob(31), zeroblob(32)",
        "zeroblob(32), zeroblob(32), zeroblob(31)",
    ] {
        let refused = ledger.conn.execute(
            &format!(
                "INSERT INTO receipt_signers (tenant, key_id, salt, public, tag) \
                 VALUES ('alpha', 1, {columns})"
            ),
            [],
        );
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.to_string().contains("CHECK")),
            "{columns}: {refused:?}"
        );
    }
    assert!(
        ledger.active_receipt_key(&host(), "alpha")?.is_none(),
        "a refused insert mints nothing"
    );
    Ok(())
}

/// One thousand concurrent provisions on one state directory each hold one
/// distinct key: no two tenants share a secret, and no provision overwrites
/// another (larry#211).
#[test]
fn sim_a_thousand_concurrent_tenant_provisions_hold_distinct_keys()
-> Result<(), Box<dyn std::error::Error>> {
    use std::sync::{Arc, Barrier};
    let dir = sim_tree::scratch("larry-tenant-thousand")?;
    let barrier = Arc::new(Barrier::new(32));
    let all = std::thread::scope(|scope| {
        let racers: Vec<_> = (0..32_u32)
            .map(|batch| {
                let barrier = Arc::clone(&barrier);
                let dir_path = dir.to_path_buf();
                scope.spawn(move || {
                    barrier.wait();
                    let ledger = Ledger::open(&dir_path).map_err(|error| error.to_string())?;
                    let mut ids = Vec::new();
                    let host = host();
                    for index in 0..32_u32 {
                        let tenant = format!("tenant-{batch}-{index}");
                        let (id, secret) = ledger
                            .signing_key_for(&host, &tenant)
                            .map_err(|error| error.to_string())?;
                        if id != 1 {
                            return Err("each tenant mints its own key id 1".to_owned());
                        }
                        ids.push(secret.public_key().to_bytes());
                    }
                    Ok::<_, String>(ids)
                })
            })
            .collect();
        let mut all = Vec::with_capacity(1024);
        for racer in racers {
            match racer.join() {
                Ok(Ok(ids)) => all.extend(ids),
                Ok(Err(cause)) => return Err(cause.into()),
                Err(_panicked) => return Err("a provision thread panicked".into()),
            }
        }
        Ok::<_, Box<dyn std::error::Error>>(all)
    })?;
    // One thousand tenants is 1024 draws here (32 batches of 32); all distinct.
    assert_eq!(all.len(), 1024, "one thousand provisions all land");
    let distinct = all.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        distinct.len(),
        all.len(),
        "no two tenants share a key (CWE-639)"
    );
    Ok(())
}

/// Every refusal here ends the test with what happened.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A directory outside the tenant's roots is refused on every door, however it
/// is spelled: relative, through `..`, a sibling sharing the root's name as a
/// prefix, a link out of the root, or another tenant's root (CWE-22, CWE-59,
/// larry#207, larry#635).
#[test]
fn sim_a_repository_outside_the_tenants_roots_is_refused() -> TestResult {
    let state = sim_tree::scratch("sim-policy-state")?;
    let scratch = sim_tree::scratch("sim-policy-base")?;
    let base = std::fs::canonicalize(&scratch)?;
    for name in ["a/inner", "ab", "b"] {
        std::fs::create_dir_all(base.join(name))?;
    }
    std::os::unix::fs::symlink(base.join("ab"), base.join("a/escape"))?;
    let ledger = Ledger::open(&state)?;
    ledger.set_tenant_repo_root("first", &base.join("a"))?;
    ledger.set_tenant_repo_root("second", &base.join("b"))?;
    let refused = [
        ("first", base.join("ab"), base.join("ab")),
        ("first", base.join("a/../ab"), base.join("ab")),
        ("first", base.join("a/escape"), base.join("ab")),
        ("first", base.join("b"), base.join("b")),
        ("second", base.join("a/inner"), base.join("a/inner")),
        ("second", base.clone(), base.clone()),
    ];
    for local in [true, false] {
        for &(tenant, ref asked, ref canonical) in &refused {
            let got = ledger.authorized_repo(tenant, &state, asked, local);
            assert!(
                matches!(got, Err(ExecError::RepoNotAllowed { ref repo }) if repo == canonical),
                "{tenant} {local} {}: {got:?}",
                asked.display()
            );
        }
        assert_eq!(
            ledger.authorized_repo("first", &state, &base.join("a/inner"), local)?,
            base.join("a/inner")
        );
        let relative = ledger.authorized_repo("first", &state, Path::new("a/inner"), local);
        assert!(
            matches!(relative, Err(ExecError::RepoNotAllowed { ref repo })
                if repo == Path::new("a/inner")),
            "{relative:?}"
        );
    }
    Ok(())
}

/// A path that names nothing, a root that is relative or missing and a state
/// directory that is gone each get their own typed refusal, and the state
/// directory stays refused even when it is itself an allowed root (CWE-22,
/// larry#207, larry#635).
#[test]
fn sim_each_unusable_path_gets_its_own_refusal() -> TestResult {
    let state = sim_tree::scratch("sim-policy-paths-state")?;
    let base = sim_tree::scratch("sim-policy-paths-base")?;
    let missing = base.join("missing");
    let ledger = Ledger::open(&state)?;

    let relative = ledger.set_tenant_repo_root("tenant", Path::new("some/root"));
    assert!(
        matches!(relative, Err(ExecError::RelativeRepoRoot { ref repo }) if repo == "some/root"),
        "{relative:?}"
    );
    let absent = ledger.set_tenant_repo_root("tenant", &missing);
    assert!(
        matches!(absent, Err(ExecError::RepoRoot { ref repo, ref cause })
            if *repo == missing && cause.kind() == std::io::ErrorKind::NotFound),
        "{absent:?}"
    );
    let no_repo = ledger.authorized_repo("tenant", &state, &missing, true);
    assert!(
        matches!(no_repo, Err(ExecError::RepoPath { ref repo, ref cause })
            if *repo == missing && cause.kind() == std::io::ErrorKind::NotFound),
        "{no_repo:?}"
    );
    let no_state = ledger.authorized_repo("tenant", &missing, &base, true);
    assert!(
        matches!(no_state, Err(ExecError::StateDir(ref cause))
            if cause.kind() == std::io::ErrorKind::NotFound),
        "{no_state:?}"
    );

    ledger.set_tenant_repo_root("tenant", &state)?;
    let inside = std::fs::canonicalize(&state)?;
    for local in [true, false] {
        let got = ledger.authorized_repo("tenant", &state, &state, local);
        assert!(
            matches!(got, Err(ExecError::RepoInsideState { ref repo }) if *repo == inside),
            "{got:?}"
        );
    }
    Ok(())
}

/// An evaluator origin is admitted only beneath `<state>/eval`: outside it, a
/// link leading out of it, a missing origin and a state with no evaluator
/// directory are each refused typed (CWE-59, larry#207, larry#635).
#[test]
fn sim_an_evaluator_origin_stays_beneath_its_directory() -> TestResult {
    let state = sim_tree::scratch("sim-policy-eval-state")?;
    let scratch = sim_tree::scratch("sim-policy-eval-outside")?;
    let outside = std::fs::canonicalize(&scratch)?;

    let no_eval = Ledger::authorized_eval_repo(&state, &outside);
    assert!(
        matches!(no_eval, Err(ExecError::StateDir(ref cause))
            if cause.kind() == std::io::ErrorKind::NotFound),
        "{no_eval:?}"
    );
    let origin = state.join("eval/origin");
    std::fs::create_dir_all(&origin)?;
    std::os::unix::fs::symlink(&outside, state.join("eval/escape"))?;
    assert_eq!(
        Ledger::authorized_eval_repo(&state, &origin)?,
        std::fs::canonicalize(&origin)?
    );
    for asked in [outside.clone(), state.join("eval/escape")] {
        let got = Ledger::authorized_eval_repo(&state, &asked);
        assert!(
            matches!(got, Err(ExecError::RepoInsideState { ref repo }) if *repo == outside),
            "{got:?}"
        );
    }
    let absent = state.join("eval/missing");
    let got = Ledger::authorized_eval_repo(&state, &absent);
    assert!(
        matches!(got, Err(ExecError::RepoPath { ref repo, .. }) if *repo == absent),
        "{got:?}"
    );
    Ok(())
}

/// A stored policy row is read as exactly the scopes it names: an absent or
/// blank row denies all, one unknown name refuses the whole row, a row past its
/// bound or of the wrong type is never read as a grant, and one tenant's row is
/// never another's (CWE-20, CWE-863, larry#207, larry#635).
#[test]
fn sim_a_damaged_policy_row_never_grants() -> TestResult {
    let state = sim_tree::scratch("sim-policy-rows")?;
    let ledger = Ledger::open(&state)?;
    let read = BTreeSet::from([Scope::FileRead]);
    ledger.set_tenant_policy("first", &read)?;
    assert_eq!(ledger.tenant_policy("first")?, read);
    assert_eq!(ledger.tenant_policy("second")?, BTreeSet::new());
    let damage = |row: &str| {
        ledger.conn.execute(
            "UPDATE tenant_policies SET scopes = ?1 WHERE tenant = 'first'",
            [row],
        )
    };
    for (row, want) in [
        ("", BTreeSet::new()),
        (" , ,", BTreeSet::new()),
        (" , file.read ,", read),
    ] {
        damage(row)?;
        assert_eq!(ledger.tenant_policy("first")?, want, "{row:?}");
    }
    for (row, unknown) in [
        ("file.read,root.all", "root.all"),
        ("FILE.READ", "FILE.READ"),
        ("file.read;process.spawn", "file.read;process.spawn"),
    ] {
        damage(row)?;
        let got = ledger.tenant_policy("first");
        assert!(
            matches!(got, Err(ExecError::BadPolicy { ref value }) if value == unknown),
            "{row:?}: {got:?}"
        );
    }
    damage(&"x".repeat(512))?;
    assert!(damage(&"x".repeat(513)).is_err(), "the bound is 512");
    ledger.conn.execute(
        "UPDATE tenant_policies SET scopes = x'66696c65' WHERE tenant = 'first'",
        [],
    )?;
    let blob = ledger.tenant_policy("first");
    assert!(matches!(blob, Err(ExecError::Sql(_))), "{blob:?}");
    Ok(())
}

/// The seal a prepared run hands every door is the tenant's active key under its
/// own id, before and after a rotation, so what `larry verify` reads accepts what
/// was sealed with it (larry#211, larry#506).
#[test]
fn sim_a_prepared_runs_seal_is_the_tenants_active_key() -> TestResult {
    use crate::executor::prepared::prepare;
    use crate::executor::{Report, Settings, rotate_receipt_key, verify_state_report};
    let state = sim_tree::scratch("larry-prepared-seal")?;
    let keys = sim_tree::scratch("larry-prepared-seal-host")?;
    let read = environment(&state, &keys.join("host.key"))?;
    let settings = Settings::from_env(read.clone())?;
    for active in [1_i64, 2] {
        let prepared = prepare(&settings)?;
        let seal = prepared.seal();
        assert_eq!(seal.id, active, "the seal names the active key id");
        let body = lgwks_std::json::json!({
            "task_id": "prepared",
            "task_digest": "prepared",
            "diff": "x",
            "results": [{"argv": ["true"], "exit_code": 0, "timed_out": false}],
            "denied": [],
        });
        let sealed = Report::sealed(body, seal.key, seal.id);
        let verdict = verify_state_report(&read, sealed.bytes())?;
        assert_eq!(verdict.task_id(), "prepared", "key id {active} verifies");
        let (next, _) = rotate_receipt_key(&read)?;
        assert_eq!(next, active.saturating_add(1), "a rotation moves one id on");
    }
    Ok(())
}

/// A ledger whose policy tables are gone refuses every read and write typed, and
/// an unreadable root list never reads as a tenant with no roots, which would
/// open the local door (CWE-636, larry#207, larry#635).
#[test]
fn sim_a_lost_policy_table_fails_closed() -> TestResult {
    let state = sim_tree::scratch("sim-policy-lost-state")?;
    let work = sim_tree::scratch("sim-policy-lost-work")?;
    let ledger = Ledger::open(&state)?;
    ledger
        .conn
        .execute_batch("DROP TABLE tenant_policies; DROP TABLE tenant_repo_roots;")?;
    let scopes = BTreeSet::from([Scope::FileRead]);
    let faults = [
        ledger.set_tenant_policy("tenant", &scopes).err(),
        ledger.tenant_policy("tenant").err(),
        ledger.set_tenant_repo_root("tenant", &work).err(),
        ledger.authorized_repo("tenant", &state, &work, true).err(),
    ];
    for (index, fault) in faults.iter().enumerate() {
        assert!(
            matches!(fault, Some(ExecError::Sql(_))),
            "call {index}: {fault:?}"
        );
    }
    ledger.conn.execute_batch(
        "CREATE TABLE tenant_repo_roots(tenant TEXT, root BLOB); \
         INSERT INTO tenant_repo_roots VALUES ('tenant', x'2f');",
    )?;
    let blob = ledger.authorized_repo("tenant", &state, &work, true);
    assert!(matches!(blob, Err(ExecError::Sql(_))), "{blob:?}");
    Ok(())
}
