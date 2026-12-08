//! Seeded simulations of the kept reports' tenants and quotas (larry#781): a tenant at its
//! row or byte quota is refused and the others run, a record expires with its window,
//! concurrent claims never pass the quota, a failed write restores, and no path or name
//! reaches another tenant. The oracle is a model of the rows each tenant holds, never this
//! code's own count. Sources: CWE-770 (every bound holds exactly), CWE-639 (a key under
//! another tenant's control), CWE-22 (a path that leaves its root).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Barrier;
use std::time::Duration;

use lgwks_deps::storefront::rusqlite::{self, Connection};
use lgwks_std::json::json;
use lgwks_std::seeded::Seeded;

use super::{Claim, Ledger};
use crate::executor::receipt::seeded_key;
use crate::executor::rlimit::{CommandLimits, LimitError, Which};
use crate::executor::sim_tree::scratch;
use crate::executor::{ExecError, Report};

/// What every simulation here returns.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Seeds the row quota sweep runs.
const SEEDS: u64 = 120;

/// Seeds the byte quota sweep runs; each keeps a few MiB.
const BYTE_SEEDS: u64 = 12;

/// Seeds the retention sweep runs.
const WINDOW_SEEDS: u64 = 30;

/// Bytes in one MiB.
const MIB: usize = 1_048_576;

/// One day.
const DAY: Duration = Duration::from_secs(86_400);

/// When a simulated store's first record is kept, since the epoch.
const START: Duration = Duration::from_secs(1_900_000_000);

/// A bound no simulated report passes.
const READ_BOUND: usize = 4 * MIB;

/// The shipped row with the quota entries `entries`.
fn row(entries: &[(Which, u64)]) -> TestResult<CommandLimits> {
    let mut limits = CommandLimits::SHIPPED;
    for &(which, value) in entries {
        limits = limits
            .with(which, value)
            .map_err(|cause: LimitError| cause.to_string())?;
    }
    Ok(limits)
}

/// The quota entry a claim was refused at, or why it was not refused.
fn refused_at(claim: Result<Claim, ExecError>) -> TestResult<&'static str> {
    match claim {
        Err(ExecError::ReportQuota { name, .. }) => Ok(name),
        other => Err(format!("not a quota refusal: {other:?}").into()),
    }
}

/// The claim of `id` for `tenant` under `limits` at `now`.
fn claim(
    ledger: &Ledger,
    tenant: &str,
    id: &str,
    limits: CommandLimits,
    now: Duration,
) -> Result<Claim, ExecError> {
    ledger.claim_report(tenant, id, "digest", limits, now, READ_BOUND)
}

/// Every row of the store: its tenant, id, whether it is a hold and its byte count.
fn rows(state: &Path) -> TestResult<Vec<(String, String, bool, i64)>> {
    let store = Connection::open(state.join("executor.db"))?;
    let mut statement =
        store.prepare("SELECT tenant, task_id, held, bytes FROM reports ORDER BY task_id")?;
    let read = statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<Vec<_>, rusqlite::Error>>()?;
    Ok(read)
}

/// What the model holds for one tenant: each id's report, `None` for a hold.
type Kept = BTreeMap<String, Option<Vec<u8>>>;

/// One seed's schedule over several tenants: claims, keeps, releases and runs killed before
/// they sealed, each answer judged against the model.
fn many_tenants(ledger: &Ledger, seed: u64) -> TestResult {
    let mut rng = Seeded::from_seed(seed);
    let tenants = 2_usize.saturating_add(rng.index(4)?);
    let mut model: Vec<(String, u64, Kept)> = Vec::new();
    for tenant in 0..tenants {
        let quota = rng.below(3)?.saturating_add(1);
        model.push((format!("t{seed}-{tenant}"), quota, Kept::new()));
    }
    for step in 0..32_u32 {
        let at = rng.index(model.len())?;
        let &mut (ref tenant, quota, ref mut kept) = model.get_mut(at).ok_or("a tenant")?;
        let limits = row(&[(Which::ReportRows, quota)])?;
        let id = format!("{tenant}-run{}", rng.below(6)?);
        let answer = claim(ledger, tenant, &id, limits, START);
        let held = u64::try_from(kept.len())?;
        match kept.get(&id).cloned() {
            Some(Some(report)) => {
                assert_eq!(answer?, Claim::Kept(report), "seed {seed}/{step}");
                continue;
            }
            Some(None) => assert_eq!(answer?, Claim::Open { made: false }, "seed {seed}/{step}"),
            None if held >= quota => {
                assert_eq!(refused_at(answer)?, "report_rows", "seed {seed}/{step}");
                continue;
            }
            None => {
                assert_eq!(answer?, Claim::Open { made: true }, "seed {seed}/{step}");
                kept.insert(id.clone(), None);
            }
        }
        match rng.below(3)? {
            0 => {
                let report = format!("report of {id} at {step}").into_bytes();
                ledger.keep_report(tenant, &id, "digest", &report, START)?;
                kept.insert(id, Some(report));
            }
            1 => {
                ledger.release_report(tenant, &id)?;
                kept.remove(&id);
            }
            // Killed before it sealed: the hold stays.
            _ => {}
        }
    }
    for (tenant, kept) in model.iter().map(|entry| (&entry.0, &entry.2)) {
        for (id, report) in kept {
            assert_eq!(
                &ledger.report(tenant, id, READ_BOUND)?,
                report,
                "seed {seed}: {id}"
            );
            for other in model
                .iter()
                .map(|entry| &entry.0)
                .filter(|other| *other != tenant)
            {
                assert_eq!(
                    ledger.report(other, id, READ_BOUND)?,
                    None,
                    "seed {seed}: {other} reads {id}"
                );
            }
        }
    }
    Ok(())
}

/// Each tenant whose kept tally differs from its rows, read both ways.
fn drifted(state: &Path) -> TestResult<i64> {
    let store = Connection::open(state.join("executor.db"))?;
    Ok(store.query_row(
        "SELECT COUNT(*) FROM report_usage AS used WHERE (used.held_rows, used.held_bytes) IS NOT \
         (SELECT COUNT(*), COALESCE(SUM(bytes), 0) FROM reports WHERE tenant = used.tenant)",
        [],
        |row| row.get(0),
    )?)
}

#[test]
fn sim_a_tenant_at_its_row_quota_is_refused_and_the_others_run() -> TestResult {
    let state = scratch("larry-reports-rows")?;
    let ledger = Ledger::open(&state)?;
    for seed in 0..SEEDS {
        many_tenants(&ledger, seed)?;
        assert_eq!(
            drifted(&state)?,
            0,
            "seed {seed}: the tally is the rows' own"
        );
    }
    Ok(())
}

#[test]
fn sim_another_tenant_never_writes_releases_or_claims_a_row() -> TestResult {
    let state = scratch("larry-reports-cross")?;
    let ledger = Ledger::open(&state)?;
    let limits = row(&[])?;
    assert_eq!(
        claim(&ledger, "alpha", "run-a", limits, START)?,
        Claim::Open { made: true }
    );
    ledger.keep_report("beta", "run-a", "digest", b"beta's", START)?;
    ledger.release_report("beta", "run-a")?;
    assert!(
        matches!(
            claim(&ledger, "beta", "run-a", limits, START),
            Err(ExecError::Sql(_))
        ),
        "another tenant's id is never taken"
    );
    let untouched = vec![("alpha".to_owned(), "run-a".to_owned(), true, 0_i64)];
    assert_eq!(rows(&state)?, untouched, "alpha's hold is as it was");
    ledger.keep_report("alpha", "run-a", "digest", b"alpha's", START)?;
    ledger.release_report("alpha", "run-a")?;
    assert_eq!(
        ledger.report("alpha", "run-a", READ_BOUND)?,
        Some(b"alpha's".to_vec()),
        "a release never removes a kept report"
    );
    assert_eq!(ledger.report("beta", "run-a", READ_BOUND)?, None);
    Ok(())
}

#[test]
fn sim_the_byte_quota_refuses_when_full_and_drops_no_claimed_report() -> TestResult {
    let state = scratch("larry-reports-bytes")?;
    let ledger = Ledger::open(&state)?;
    let limits = row(&[(Which::ReportMib, 1)])?;
    // One byte under the quota still admits, and exactly the quota refuses.
    for (tenant, bytes, full) in [("under", MIB - 1, false), ("exact", MIB, true)] {
        let id = format!("{tenant}-first");
        claim(&ledger, tenant, &id, limits, START)?;
        ledger.keep_report(tenant, &id, "digest", &vec![b'r'; bytes], START)?;
        let next = claim(&ledger, tenant, &format!("{tenant}-next"), limits, START);
        if full {
            assert_eq!(refused_at(next)?, "report_mib", "{tenant}");
        } else {
            assert_eq!(next?, Claim::Open { made: true }, "{tenant}");
        }
    }
    for seed in 0..BYTE_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let tenant = format!("bytes-{seed}");
        let ids: Vec<String> = (0..3).map(|run| format!("{tenant}-{run}")).collect();
        for id in &ids {
            assert_eq!(
                claim(&ledger, &tenant, id, limits, START)?,
                Claim::Open { made: true },
                "seed {seed}"
            );
        }
        let mut total = 0_usize;
        for id in &ids {
            let length = rng.index(MIB)?;
            total = total.saturating_add(length);
            ledger.keep_report(&tenant, id, "digest", &vec![b'r'; length], START)?;
            let kept = ledger.report(&tenant, id, READ_BOUND)?;
            assert_eq!(kept.map(|report| report.len()), Some(length), "seed {seed}");
        }
        let next = claim(&ledger, &tenant, &format!("{tenant}-next"), limits, START);
        if total >= MIB {
            assert_eq!(refused_at(next)?, "report_mib", "seed {seed}: {total}");
        } else {
            assert_eq!(next?, Claim::Open { made: true }, "seed {seed}: {total}");
        }
    }
    Ok(())
}

#[test]
fn sim_a_record_expires_with_its_own_tenants_window() -> TestResult {
    let state = scratch("larry-reports-days")?;
    let ledger = Ledger::open(&state)?;
    let store = Connection::open(state.join("executor.db"))?;
    for seed in 0..WINDOW_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let days = u32::try_from(rng.below(40)?.saturating_add(1))?;
        let limits = row(&[(Which::ReportDays, u64::from(days)), (Which::ReportRows, 1)])?;
        let longer = row(&[(Which::ReportDays, u64::from(days).saturating_add(1))])?;
        let (tenant, other) = (format!("days-{seed}"), format!("long-{seed}"));
        for (owner, row_limits) in [(&tenant, limits), (&other, longer)] {
            let id = format!("{owner}-kept");
            claim(&ledger, owner, &id, row_limits, START)?;
            ledger.keep_report(owner, &id, "digest", b"evidence", START)?;
        }
        let window = DAY.saturating_mul(days);
        let last = START.saturating_add(window);
        let id = format!("{tenant}-kept");
        assert_eq!(
            claim(&ledger, &tenant, &id, limits, last)?,
            Claim::Kept(b"evidence".to_vec()),
            "seed {seed}: kept to the last millisecond of {days} days"
        );
        let past = last.saturating_add(Duration::from_millis(1));
        // The quota of one row is free again, because the record is gone.
        assert_eq!(
            claim(&ledger, &tenant, &format!("{tenant}-new"), limits, past)?,
            Claim::Open { made: true },
            "seed {seed}"
        );
        assert_eq!(
            ledger.report(&tenant, &id, READ_BOUND)?,
            None,
            "seed {seed}"
        );
        let kept = format!("{other}-kept");
        assert!(
            ledger.report(&other, &kept, READ_BOUND)?.is_some(),
            "seed {seed}: another tenant's window is its own"
        );
        // A row from before the tenant column belongs to nobody and keeps the shipped days.
        let legacy = format!("legacy-{seed}");
        store.execute(
            "INSERT INTO reports (task_id, task_digest, report, bytes, kept_at) \
             VALUES (?1, 'digest', X'6F6C64', 3, ?2)",
            rusqlite::params![legacy, i64::try_from(START.as_millis())?],
        )?;
        let shipped = START.saturating_add(DAY.saturating_mul(30));
        assert_eq!(
            claim(&ledger, &tenant, &legacy, limits, shipped)?,
            Claim::Kept(b"old".to_vec()),
            "seed {seed}: a retry that derives the id is answered"
        );
        let after = shipped.saturating_add(Duration::from_millis(1));
        claim(&ledger, &tenant, &format!("{tenant}-after"), longer, after)?;
        assert_eq!(
            ledger.report(&tenant, &legacy, READ_BOUND)?,
            None,
            "seed {seed}: and it expires after them"
        );
    }
    Ok(())
}

#[test]
fn sim_a_hundred_claims_at_once_admit_exactly_the_quota() -> TestResult {
    /// Claimers racing, each on its own connection.
    const CLAIMERS: usize = 100;
    for seed in 0..4_u64 {
        let mut rng = Seeded::from_seed(seed);
        let quota = rng.below(40)?.saturating_add(1);
        let state = scratch("larry-reports-race")?;
        drop(Ledger::open(&state)?);
        let limits = row(&[(Which::ReportRows, quota)])?;
        let barrier = Barrier::new(CLAIMERS);
        let answers: Vec<Result<bool, String>> = std::thread::scope(|scope| {
            let claimers: Vec<_> = (0..CLAIMERS)
                .map(|claimer| {
                    let (state, barrier) = (&state, &barrier);
                    scope.spawn(move || {
                        let ledger = Ledger::open(state);
                        barrier.wait();
                        let id = format!("race-{claimer}");
                        let ledger = ledger.map_err(|cause| cause.to_string())?;
                        match claim(&ledger, "racer", &id, limits, START) {
                            Ok(answer) => Ok(answer == Claim::Open { made: true }),
                            Err(ExecError::ReportQuota { .. }) => Ok(false),
                            Err(other) => Err(other.to_string()),
                        }
                    })
                })
                .collect();
            claimers
                .into_iter()
                .map(|claimer| match claimer.join() {
                    Ok(answer) => answer,
                    Err(_panicked) => Err("a claimer panicked".to_owned()),
                })
                .collect()
        });
        let mut admitted = 0_u64;
        for answer in answers {
            admitted = admitted.saturating_add(u64::from(answer?));
        }
        assert_eq!(admitted, quota, "seed {seed}");
        assert_eq!(u64::try_from(rows(&state)?.len())?, quota, "seed {seed}");
    }
    Ok(())
}

#[test]
fn sim_a_write_that_fails_part_way_restores_and_runs_again() -> TestResult {
    let state = scratch("larry-reports-crash")?;
    let limits = row(&[(Which::ReportRows, 2), (Which::ReportDays, 1)])?;
    let store = || Connection::open(state.join("executor.db"));
    let ledger = Ledger::open(&state)?;
    claim(&ledger, "alpha", "old", limits, START)?;
    ledger.keep_report("alpha", "old", "digest", b"evidence", START)?;
    let later = START.saturating_add(DAY.saturating_mul(2));
    // The claim's insert fails after its expiry ran: neither stands.
    store()?.execute_batch(
        "CREATE TRIGGER full BEFORE INSERT ON reports BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )?;
    assert!(matches!(
        claim(&ledger, "alpha", "new", limits, later),
        Err(ExecError::Sql(_))
    ));
    assert_eq!(rows(&state)?.len(), 1, "the failed claim changed nothing");
    store()?.execute_batch("DROP TRIGGER full;")?;
    assert_eq!(
        claim(&ledger, "alpha", "new", limits, later)?,
        Claim::Open { made: true }
    );
    // The process dies here: the next one finds the hold and nothing half written.
    drop(ledger);
    let reopened = Ledger::open(&state)?;
    assert_eq!(
        claim(&reopened, "alpha", "new", limits, later)?,
        Claim::Open { made: false }
    );
    store()?.execute_batch(
        "CREATE TRIGGER full BEFORE UPDATE ON reports BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )?;
    assert!(matches!(
        reopened.keep_report("alpha", "new", "digest", b"report", later),
        Err(ExecError::Sql(_))
    ));
    assert_eq!(reopened.report("alpha", "new", READ_BOUND)?, None);
    store()?.execute_batch("DROP TRIGGER full;")?;
    reopened.keep_report("alpha", "new", "digest", b"report", later)?;
    assert_eq!(
        rows(&state)?,
        vec![("alpha".to_owned(), "new".to_owned(), false, 6)]
    );
    let sound: String = store()?.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    assert_eq!(sound, "ok");
    Ok(())
}

/// A sealed report of nothing, under a seeded key.
fn sealed(seed: u64) -> Report {
    let key = seeded_key(&mut Seeded::from_seed(seed));
    Report::sealed(json!({"task_id": "run", "results": []}), &key, 1)
}

#[test]
fn sim_a_claim_is_settled_by_what_the_run_left() -> TestResult {
    let state = scratch("larry-reports-settle")?;
    let ledger = Ledger::open(&state)?;
    let limits = row(&[])?;
    let open = |id: &str| claim(&ledger, "alpha", id, limits, START);
    let settle =
        |id: &str, made, ran| ledger.settle_report(("alpha", id, "digest"), made, ran, START);
    open("sealed")?;
    let report = settle("sealed", true, Ok(sealed(1)))?;
    assert_eq!(
        ledger.report("alpha", "sealed", READ_BOUND)?.as_deref(),
        Some(report.bytes())
    );
    open("refused")?;
    assert!(matches!(
        settle("refused", true, Err(ExecError::Cancelled)),
        Err(ExecError::Cancelled)
    ));
    open("killed")?;
    // A later try that did not make the hold leaves it where it is.
    assert!(settle("killed", false, Err(ExecError::Cancelled)).is_err());
    let left: Vec<(String, bool)> = rows(&state)?
        .into_iter()
        .map(|(_, id, held, _)| (id, held))
        .collect();
    assert_eq!(
        left,
        vec![("killed".to_owned(), true), ("sealed".to_owned(), false)]
    );
    Connection::open(state.join("executor.db"))?.execute_batch(
        "CREATE TRIGGER stuck BEFORE DELETE ON reports BEGIN SELECT RAISE(ABORT, 'stuck'); END;",
    )?;
    match settle("killed", true, Err(ExecError::Cancelled)) {
        Err(ExecError::Cleanup { cause, step, .. }) => {
            assert!(matches!(*cause, ExecError::Cancelled), "{cause}");
            assert_eq!(step, "the report row claim could not be released");
        }
        other => return Err(format!("not a cleanup refusal: {other:?}").into()),
    }
    Ok(())
}

#[test]
fn sim_no_name_or_path_reaches_another_tenant() -> TestResult {
    let state = scratch("larry-reports-paths")?;
    let roots = scratch("larry-reports-roots")?;
    for tenant in ["alpha", "beta"] {
        std::fs::create_dir_all(roots.join(tenant).join("repo"))?;
    }
    let ledger = Ledger::open(&state)?;
    for tenant in ["alpha", "beta"] {
        ledger.set_tenant_repo_root(tenant, &roots.join(tenant))?;
    }
    for name in ["../beta", "beta/..", "alpha/../beta", "/beta", "beta\0"] {
        let read = |variable: &str| (variable == "LARRY_TENANT").then(|| name.to_owned());
        assert!(
            matches!(
                Ledger::open_selected(&state, &read),
                Err(ExecError::BadTenant { .. })
            ),
            "{name:?} names a tenant"
        );
    }
    let theirs = roots.join("beta").join("repo");
    for path in [
        theirs.clone(),
        roots.join("alpha").join("..").join("beta").join("repo"),
    ] {
        assert!(
            matches!(
                ledger.authorized_repo("alpha", &state, &path, false),
                Err(ExecError::RepoNotAllowed { .. })
            ),
            "{} is beta's",
            path.display()
        );
    }
    std::os::unix::fs::symlink(&theirs, roots.join("alpha").join("link"))?;
    assert!(matches!(
        ledger.authorized_repo("alpha", &state, &roots.join("alpha").join("link"), false),
        Err(ExecError::RepoNotAllowed { .. })
    ));
    assert!(
        ledger
            .authorized_repo("beta", &state, &theirs, false)
            .is_ok()
    );
    Ok(())
}

#[test]
fn sim_a_store_from_before_the_tenant_column_keeps_its_reports() -> TestResult {
    let state = scratch("larry-reports-upgrade")?;
    drop(Ledger::open(&state)?);
    let store = Connection::open(state.join("executor.db"))?;
    // The store as step 17 left it, holding one report.
    store.execute_batch(
        "DROP INDEX reports_tenant; DROP TABLE report_usage; DROP TRIGGER report_added; \
         DROP TRIGGER report_filled; DROP TRIGGER report_removed; \
         DROP TRIGGER evidence_added; DROP TRIGGER evidence_removed; \
         DROP INDEX run_evidence_tenant; DROP TABLE run_evidence; DROP TABLE evidence_usage; \
         ALTER TABLE reports DROP COLUMN tenant; \
         ALTER TABLE reports DROP COLUMN bytes; ALTER TABLE reports DROP COLUMN kept_at; \
         ALTER TABLE reports DROP COLUMN held; ALTER TABLE live_groups DROP COLUMN tenant; \
         ALTER TABLE tenant_command_limits DROP COLUMN report_rows; \
         ALTER TABLE tenant_command_limits DROP COLUMN report_mib; \
         ALTER TABLE tenant_command_limits DROP COLUMN report_days; \
         ALTER TABLE tenant_command_limits DROP COLUMN evidence_rows; \
         ALTER TABLE tenant_command_limits DROP COLUMN evidence_mib; \
         ALTER TABLE tenant_command_limits DROP COLUMN evidence_days; \
         INSERT INTO tenant_command_limits VALUES ('alpha', 64, 1, 1, 16, 1, 16, 4); \
         INSERT INTO reports (task_id, task_digest, report) VALUES ('before', 'd', X'6F6C64'); \
         PRAGMA user_version = 17;",
    )?;
    let ledger = Ledger::open(&state)?;
    let limits = ledger.command_limits("alpha")?;
    for which in [Which::ReportRows, Which::ReportMib, Which::ReportDays] {
        assert_eq!(limits.get(which), CommandLimits::SHIPPED.get(which));
    }
    assert_eq!(
        rows(&state)?,
        vec![(String::new(), "before".to_owned(), false, 3)]
    );
    assert_eq!(
        ledger.report("alpha", "before", READ_BOUND)?,
        Some(b"old".to_vec())
    );
    let kept_at: i64 = store.query_row("SELECT kept_at FROM reports", [], |row| row.get(0))?;
    let upgraded = Duration::from_millis(u64::try_from(kept_at)?);
    assert!(
        upgraded > DAY,
        "the window starts at the upgrade, not the epoch"
    );
    let full = row(&[(Which::ReportRows, 1)])?;
    assert_eq!(
        claim(&ledger, "alpha", "mine", full, upgraded)?,
        Claim::Open { made: true },
        "a row from before counts against nobody"
    );
    Ok(())
}
