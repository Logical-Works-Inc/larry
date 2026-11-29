//! Seeded adversarial simulations of the receipt seed at rest (larry#501, ADR 0198):
//! the upgrade of a store that held seeds in clear, a start that dies inside it, and
//! rows that were changed, moved or written under another host's key. One seed
//! drives every tenant and every abort point.
//!
//! Source: CWE-312 (cleartext storage), CWE-345 (insufficient verification of data
//! authenticity) and NIST SP 800-57 part 1 (a retired key verifies and never signs).

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use lgwks_deps::storefront::rusqlite;
use lgwks_std::seeded::Seeded;
use lgwks_std::sign::SecretKey;

use super::super::Ledger;
use crate::executor::journal_key::HostKey;
use crate::executor::{ExecError, Report, sim_tree, verify_state_report};

/// Every refusal here ends the test with what happened.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A host key of one repeated byte.
fn host(byte: u8) -> HostKey {
    HostKey::new([byte; 32])
}

/// The 32 bytes `stream` draws next.
fn drawn(stream: &mut Seeded) -> [u8; 32] {
    let mut seed = [0_u8; 32];
    for chunk in seed.chunks_mut(8) {
        for (byte, drawn) in chunk.iter_mut().zip(stream.next_u64().to_le_bytes()) {
            *byte = drawn;
        }
    }
    seed
}

/// Writes `seed` as the build before the change stored it: the door that build
/// used is opened again for the one write.
fn store_in_clear(ledger: &Ledger, tenant: &str, key_id: i64, seed: &[u8; 32]) -> TestResult {
    ledger
        .conn
        .execute_batch("DROP TRIGGER IF EXISTS receipt_keys_closed")?;
    ledger.conn.execute(
        "INSERT INTO receipt_keys (tenant, key_id, seed) VALUES (?1, ?2, ?3)",
        rusqlite::params![tenant, key_id, seed.as_slice()],
    )?;
    Ok(())
}

/// Whether any file directly under `state` holds `needle`.
fn stored_in(state: &Path, needle: &[u8; 32]) -> Result<bool, std::io::Error> {
    for entry in std::fs::read_dir(state)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            continue;
        }
        let bytes = std::fs::read(entry.path())?;
        if bytes.windows(needle.len()).any(|window| window == needle) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// How many rows `query` counts.
fn count(ledger: &Ledger, query: &str) -> Result<i64, rusqlite::Error> {
    ledger.conn.query_row(query, [], |row| row.get::<_, i64>(0))
}

/// A report sealed under `seed` as key id `key_id`, as the build before sealed it.
fn sealed_under(seed: [u8; 32], key_id: i64) -> Report {
    let body = lgwks_std::json::json!({
        "task_id": "before",
        "task_digest": "before",
        "diff": "x",
        "results": [{"argv": ["true"], "exit_code": 0, "timed_out": false}],
        "denied": [],
    });
    Report::sealed(body, &SecretKey::from_seed(seed), key_id)
}

/// The environment `larry verify` reads for `state` as `tenant` on the host whose
/// key file is `key`.
fn environment(
    state: &Path,
    key: &Path,
    tenant: &str,
) -> Result<impl Fn(&str) -> Option<String>, Box<dyn std::error::Error>> {
    let state = state.to_str().ok_or("a UTF-8 scratch")?.to_owned();
    let key = key.to_str().ok_or("a UTF-8 scratch")?.to_owned();
    let tenant = tenant.to_owned();
    Ok(move |name: &str| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        "LARRY_TENANT" => Some(tenant.clone()),
        _ => None,
    })
}

/// A store the build before the change left: each tenant's seeds in clear, oldest id
/// first. Its upgrade leaves no seed byte in any file, verifies every old receipt by
/// its id, signs under the next id and changes nothing when it runs again.
#[test]
fn sim_a_store_from_before_the_change_is_retired_once_and_its_receipts_verify() -> TestResult {
    for seed in 0..8_u64 {
        let mut stream = Seeded::from_seed(0x0501_u64.wrapping_add(seed));
        let state = sim_tree::scratch("larry-seed-upgrade")?;
        let keys = sim_tree::scratch("larry-seed-upgrade-host")?;
        let key_file = keys.join("host.key");
        let ledger = Ledger::open(&state)?;
        let ids = i64::try_from(stream.below(3)?)?.saturating_add(1);
        let tenants = ["ada", "bo"];
        let mut old = Vec::new();
        for tenant in tenants {
            let name = tenant_text(tenant)?;
            for key_id in 1..=ids {
                let clear = drawn(&mut stream);
                store_in_clear(&ledger, &name, key_id, &clear)?;
                old.push((tenant, name.clone(), key_id, clear));
            }
        }
        for row in &old {
            assert!(
                stored_in(&state, &row.3)?,
                "seed {seed}: the old store holds it"
            );
        }

        let read = environment(&state, &key_file, "ada")?;
        let first = old.first().ok_or("every store holds a seed")?;
        let (first_tenant, first_name) = (first.0, first.1.clone());
        let host = HostKey::from_env(&read, &std::fs::canonicalize(&state)?)?;
        let (active, signer) = ledger.signing_key_for(&host, &first_name)?;
        assert_eq!(
            active,
            ids.saturating_add(1),
            "seed {seed}: {first_tenant} signs under the next id"
        );
        for row in &old {
            assert!(
                !stored_in(&state, &row.3)?,
                "seed {seed}: no file holds a seed"
            );
            let read = environment(&state, &key_file, row.0)?;
            let verdict = verify_state_report(&read, sealed_under(row.3, row.2).bytes())?;
            assert_eq!(
                verdict.task_id(),
                "before",
                "seed {seed}: id {} verifies",
                row.2
            );
            let (_, now) = ledger.signing_key_for(&host, &row.1)?;
            assert_ne!(
                now.public_key(),
                SecretKey::from_seed(row.3).public_key(),
                "seed {seed}: a seed that was in clear never signs again"
            );
        }
        let rows = "SELECT COUNT(*) FROM receipt_signers";
        let before = count(&ledger, rows)?;
        assert_eq!(
            before,
            ids.saturating_add(1).saturating_mul(2),
            "seed {seed}"
        );
        let again = Ledger::open(&state)?.signing_key_for(&host, &first_name)?;
        assert_eq!(again.0, active, "seed {seed}: a second start moves nothing");
        assert_eq!(again.1.public_key(), signer.public_key(), "seed {seed}");
        assert_eq!(count(&ledger, rows)?, before, "seed {seed}");
        assert_eq!(count(&ledger, "SELECT COUNT(*) FROM receipt_scrub")?, 0);
    }
    Ok(())
}

/// The stored text of the tenant `name` selects.
fn tenant_text(name: &str) -> Result<String, ExecError> {
    let tenant = crate::executor::identity::named_tenant(name)?;
    Ok(lgwks_std::hex::encode(tenant.as_bytes()))
}

/// A start that dies at any point of the move leaves every seed where it was and no
/// signer row; the next start moves them all.
#[test]
fn sim_a_start_that_dies_inside_the_upgrade_upgrades_again() -> TestResult {
    for seed in 0..8_u64 {
        let mut stream = Seeded::from_seed(0x0501_0000_u64.wrapping_add(seed));
        let state = sim_tree::scratch("larry-seed-crash")?;
        let ledger = Ledger::open(&state)?;
        let tenants = ["alpha", "beta", "gamma"];
        let mut clear = Vec::new();
        for tenant in tenants {
            let held = drawn(&mut stream);
            store_in_clear(&ledger, tenant, 1, &held)?;
            clear.push(held);
        }
        // Each tenant writes a retired row and then its successor: die before one
        // of those six writes.
        let survive = stream.below(6)?;
        ledger.conn.execute_batch(&format!(
            "CREATE TRIGGER dies BEFORE INSERT ON receipt_signers \
             WHEN (SELECT COUNT(*) FROM receipt_signers) = {survive} \
             BEGIN SELECT RAISE(ABORT, 'the start dies here'); END"
        ))?;
        let died = ledger.signing_key_for(&host(7), "alpha");
        assert!(
            matches!(died, Err(ExecError::Sql(_))),
            "seed {seed}: {died:?}"
        );
        assert_eq!(count(&ledger, "SELECT COUNT(*) FROM receipt_keys")?, 3);
        assert_eq!(count(&ledger, "SELECT COUNT(*) FROM receipt_signers")?, 0);
        assert_eq!(count(&ledger, "SELECT COUNT(*) FROM receipt_scrub")?, 0);

        ledger.conn.execute_batch("DROP TRIGGER dies")?;
        let (id, _) = ledger.signing_key_for(&host(7), "alpha")?;
        assert_eq!(id, 2, "seed {seed}");
        assert_eq!(count(&ledger, "SELECT COUNT(*) FROM receipt_keys")?, 0);
        assert_eq!(count(&ledger, "SELECT COUNT(*) FROM receipt_signers")?, 6);
        for held in &clear {
            assert!(!stored_in(&state, held)?, "seed {seed}");
        }
    }
    Ok(())
}

/// A start that dies after the move and before the rewrite: the next call finishes
/// the rewrite, so the deleted seed does not stay in a file.
#[test]
fn sim_a_start_that_dies_before_the_rewrite_finishes_it() -> TestResult {
    let mut stream = Seeded::from_seed(0x0501_0001);
    let state = sim_tree::scratch("larry-seed-scrub")?;
    let ledger = Ledger::open(&state)?;
    let held = drawn(&mut stream);
    store_in_clear(&ledger, "alpha", 1, &held)?;
    ledger.move_clear_seeds(&host(7))?;
    assert_eq!(count(&ledger, "SELECT COUNT(*) FROM receipt_scrub")?, 1);
    assert!(
        stored_in(&state, &held)?,
        "deleting a row alone leaves its bytes"
    );
    let reopened = Ledger::open(&state)?;
    assert!(reopened.active_receipt_key(&host(7), "alpha")?.is_some());
    assert!(!stored_in(&state, &held)?);
    assert_eq!(count(&reopened, "SELECT COUNT(*) FROM receipt_scrub")?, 0);
    Ok(())
}

/// A row that another host wrote, or that was changed or moved to another tenant or
/// id, signs and verifies nothing; the refusal names its id.
#[test]
fn sim_a_changed_moved_or_foreign_row_is_refused_typed() -> TestResult {
    let damage = [
        "UPDATE receipt_signers SET public = (SELECT public FROM receipt_signers \
         WHERE tenant = 'other') WHERE tenant = 'alpha'",
        "UPDATE receipt_signers SET salt = zeroblob(32) WHERE tenant = 'alpha'",
        "UPDATE receipt_signers SET salt = NULL WHERE tenant = 'alpha'",
        "UPDATE receipt_signers SET tag = zeroblob(32) WHERE tenant = 'alpha'",
        "UPDATE receipt_signers SET key_id = 9 WHERE tenant = 'alpha'",
        "DELETE FROM receipt_signers WHERE tenant = 'alpha'; \
         UPDATE receipt_signers SET tenant = 'alpha' WHERE tenant = 'other'",
    ];
    for (case, sql) in damage.iter().enumerate() {
        let state = sim_tree::scratch("larry-seed-damage")?;
        let ledger = Ledger::open(&state)?;
        ledger.signing_key_for(&host(7), "alpha")?;
        ledger.signing_key_for(&host(7), "other")?;
        ledger.conn.execute_batch(sql)?;
        let signed = ledger.signing_key_for(&host(7), "alpha");
        assert!(
            matches!(signed, Err(ExecError::ForeignReceiptKey { .. })),
            "case {case}: {signed:?}"
        );
        let read = ledger.active_receipt_key(&host(7), "alpha");
        assert!(
            matches!(read, Err(ExecError::ForeignReceiptKey { .. })),
            "case {case}: {read:?}"
        );
    }
    let state = sim_tree::scratch("larry-seed-foreign")?;
    let ledger = Ledger::open(&state)?;
    ledger.signing_key_for(&host(7), "alpha")?;
    let foreign = ledger.receipt_public_key(&host(8), "alpha", 1);
    assert!(
        matches!(foreign, Err(ExecError::ForeignReceiptKey { key_id: 1 })),
        "{foreign:?}"
    );
    Ok(())
}

/// The two tables the build before wrote seeds to refuse every new one, so an older
/// build on this store fails closed instead of putting a seed back.
#[test]
fn sim_an_older_build_can_no_longer_store_a_seed() -> TestResult {
    let state = sim_tree::scratch("larry-seed-closed")?;
    let ledger = Ledger::open(&state)?;
    for statement in [
        "INSERT INTO receipt_key (id, seed) VALUES (1, zeroblob(32))",
        "INSERT OR IGNORE INTO receipt_keys (tenant, key_id, seed) \
         VALUES ('alpha', 1, zeroblob(32))",
    ] {
        let refused = ledger.conn.execute(statement, []);
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.to_string().contains("never stored")),
            "{statement}: {refused:?}"
        );
    }
    assert!(!ledger.holds_clear_seed()?);
    Ok(())
}

/// A tenant keeps its newest sixteen ids: the seventeenth drops the oldest.
#[test]
fn sim_a_rotation_keeps_the_newest_sixteen_ids() -> TestResult {
    let state = sim_tree::scratch("larry-seed-history")?;
    let ledger = Ledger::open(&state)?;
    ledger.signing_key_for(&host(7), "alpha")?;
    for expected in 2..=17_i64 {
        assert_eq!(ledger.rotate_receipt_key(&host(7), "alpha")?.0, expected);
    }
    assert!(ledger.receipt_public_key(&host(7), "alpha", 1)?.is_none());
    assert!(ledger.receipt_public_key(&host(7), "alpha", 2)?.is_some());
    Ok(())
}

/// Executors racing their first receipt on one fresh state directory all sign
/// under the tenant's key id 1, a reopen keeps it, the store is owner-only, and another
/// directory (another tenant) holds another key (larry#86, larry#211).
#[test]
fn sim_racing_first_uses_share_one_signing_key() -> TestResult {
    /// Racers per round: past the two executors the journeys start together.
    const RACERS: usize = 16;
    /// Rounds, each on a fresh directory.
    const ROUNDS: usize = 8;
    let host = host(0x21);
    let mut keys_per_round: Vec<[u8; 32]> = Vec::with_capacity(ROUNDS);
    for _round in 0..ROUNDS {
        let directory = sim_tree::scratch("larry-seed-race")?;
        let barrier = std::sync::Barrier::new(RACERS);
        let signed = std::thread::scope(|scope| {
            let racers: Vec<_> = (0..RACERS)
                .map(|_racer| {
                    scope.spawn(|| {
                        barrier.wait();
                        Ledger::open(&directory)
                            .and_then(|ledger| {
                                let tenant = ledger.dir_tenant(&directory)?;
                                let tenant = lgwks_std::hex::encode(tenant.as_bytes());
                                ledger
                                    .signing_key_for(&host, &tenant)
                                    .map(|(_, key)| key.public_key().to_bytes())
                            })
                            .map_err(|error| error.to_string())
                    })
                })
                .collect();
            racers
                .into_iter()
                .map(|racer| match racer.join() {
                    Ok(outcome) => outcome,
                    Err(_panicked) => Err("a racer panicked".to_owned()),
                })
                .collect::<Result<Vec<[u8; 32]>, String>>()
        })?;
        let first = *signed.first().ok_or("every round draws a key")?;
        assert!(
            signed.iter().all(|key| *key == first),
            "every racer on one directory signs under one key"
        );
        let reopened = Ledger::open(&directory)?;
        let tenant = reopened.dir_tenant(&directory)?;
        let tenant = lgwks_std::hex::encode(tenant.as_bytes());
        let (id, kept) = reopened.signing_key_for(&host, &tenant)?;
        assert_eq!(id, 1, "the first seal mints key id 1");
        assert_eq!(
            kept.public_key().to_bytes(),
            first,
            "a reopen keeps the key"
        );
        let mode = std::fs::metadata(directory.join("executor.db"))?
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the store is owner-only");
        keys_per_round.push(first);
    }
    let distinct = keys_per_round
        .iter()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        distinct.len(),
        ROUNDS,
        "each state directory draws its own key"
    );
    Ok(())
}
