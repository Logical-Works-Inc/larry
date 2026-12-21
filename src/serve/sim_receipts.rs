//! Seeded simulations of a tenant's receipt asks through the one door (larry#836).
//!
//! Source: CWE-639 (a tenant reaching another's record by naming it), CWE-203 (an answer
//! that tells which records exist), CWE-770 (unbounded work per caller), the keyset
//! pagination rule (a page starts after the last row of the one before, so no row is read
//! twice or skipped) and the estate's rule that one seed drives a schedule and the same
//! seed gives the same trace. Requirement proved: over many tenants and a thousand asks at
//! once each tenant reads only what the model says it keeps; the pages of a list hold every
//! kept report once, newest first; a hold and a row from before tenants are never shown.
//! The oracle is the model of the rows written, never the query's own count.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use lgwks_deps::storefront::rusqlite::{self, Connection};
use lgwks_runtime::app::{EffectResult, Principal, Provider};
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;

use super::{Answer, Ask, Door, THREADS, unframed};
use crate::executor::sim_tree::scratch;
use crate::executor::{Ledger, Shelves};
use crate::serve::observe;
use crate::serve::receipts::{list, read};
use crate::sim_error::SimError;

/// What every test here returns.
type TestResult = Result<(), SimError>;

/// The seeds every sim sweeps.
const SEEDS: [u64; 3] = [1, 0x5EED_0836, 0xDEAD_BEEF];

/// Tenants a world holds.
const TENANTS: usize = 24;

/// Asks held at once.
const AT_ONCE: usize = 1_000;

/// The receipts one page holds, as ADR 0237 states it, written here and not read from the
/// code under test.
const PAGE: usize = 100;

/// When the first report of a world is kept, since the epoch.
const START: Duration = Duration::from_secs(1_900_000_000);

/// One report the model says a tenant keeps.
#[derive(Debug, Clone)]
struct Row {
    /// When it was kept, in milliseconds.
    at_ms: i64,
    /// Its id.
    task_id: String,
    /// Its bytes.
    report: String,
}

/// The reader of the world's environment for `tenant`.
fn env_of(state: &str, tenant: &str) -> impl Fn(&str) -> Option<String> + use<> {
    let (state, tenant) = (String::from(state), String::from(tenant));
    move |name: &str| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "LARRY_TENANT" => Some(tenant.clone()),
        _ => None,
    }
}

/// The store and the row text of `tenant`, made if the store does not exist.
fn open(state: &str, tenant: &str) -> Result<(Ledger, String), SimError> {
    let read = env_of(state, tenant);
    let (ledger, _, owner) = Ledger::open_selected(Path::new(state), &read)?;
    Ok((ledger, owner))
}

/// `answer` as the door sends it: its status and body.
fn sent(answer: Answer) -> (u16, Vec<u8>) {
    unframed(&EffectResult::Value(answer.framed().into_boxed_slice()))
}

/// A name for the `index`th tenant of a world.
fn name(index: usize) -> String {
    format!("tenant-{index}")
}

/// Keeps `count` seeded reports of `tenant` and returns them newest first, the order owed.
/// Draws from few instants, so many reports share one and the id breaks the tie.
fn keep(state: &str, tenant: &str, count: usize, rng: &mut Seeded) -> Result<Vec<Row>, SimError> {
    let (ledger, owner) = open(state, tenant)?;
    let mut rows = Vec::with_capacity(count);
    for index in 0..count {
        let at = START.saturating_add(Duration::from_millis(u64::try_from(rng.index(8)?)?));
        let task_id = format!("{tenant}-run-{index}");
        let report =
            json!({ "task_id": task_id, "of": tenant, "pad": rng.index(1_000)? }).to_string();
        ledger.keep_report(&owner, &task_id, "digest", report.as_bytes(), at)?;
        rows.push(Row {
            at_ms: i64::try_from(at.as_millis())?,
            task_id,
            report,
        });
    }
    rows.sort_by(|left, right| (right.at_ms, &right.task_id).cmp(&(left.at_ms, &left.task_id)));
    Ok(rows)
}

/// The list entry owed for `row`.
fn entry(row: &Row) -> Value {
    json!({
        "task_id": row.task_id,
        "task_digest": "digest",
        "bytes": row.report.len(),
        "kept_at_ms": row.at_ms,
    })
}

/// Every entry of `tenant`'s list, following `next` until there is none, and the page count.
fn walked(state: &str, tenant: &str) -> Result<(Vec<Value>, usize), SimError> {
    let mut entries = Vec::new();
    let mut after = Value::Null;
    let mut pages = 0_usize;
    loop {
        let body = json!({ "after": after }).to_string();
        let (status, said) = sent(list(
            &env_of(state, tenant),
            &Shelves::default(),
            tenant,
            body.as_bytes(),
        ));
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&said));
        let page: Value = json::from_slice(&said)?;
        let receipts = page
            .get("receipts")
            .and_then(Value::as_array)
            .ok_or(SimError::Missing("receipts"))?;
        assert!(receipts.len() <= PAGE, "a page is bounded");
        entries.extend(receipts.iter().cloned());
        pages = pages.saturating_add(1);
        after = page.get("next").cloned().ok_or(SimError::Missing("next"))?;
        if after.is_null() {
            return Ok((entries, pages));
        }
        assert_eq!(receipts.len(), PAGE, "only a full page names a next");
        assert!(pages < 100, "the walk ends");
    }
}

#[test]
fn sim_the_pages_of_a_list_hold_every_kept_report_once_newest_first() -> TestResult {
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let dir = scratch("larry-receipts-pages")?;
        let state = dir.display().to_string();
        // One page exactly, one past it, and several pages.
        for count in [0, 1, PAGE, PAGE.saturating_add(1), PAGE.saturating_mul(2)] {
            let tenant = format!("holds-{count}");
            let rows = keep(&state, &tenant, count, &mut rng)?;
            let owed: Vec<Value> = rows.iter().map(entry).collect();
            let (entries, pages) = walked(&state, &tenant)?;
            assert_eq!(entries, owed, "seed {seed:#x}, {count} kept");
            assert_eq!(
                pages,
                count.div_ceil(PAGE).max(1),
                "seed {seed:#x}, {count} kept: no empty page follows a full one"
            );
        }
    }
    Ok(())
}

#[test]
fn a_hold_a_row_from_before_tenants_and_a_foreign_row_are_never_shown() -> TestResult {
    let dir = scratch("larry-receipts-hidden")?;
    let state = dir.display().to_string();
    let (ledger, owner) = open(&state, "acme")?;
    let (_, other) = open(&state, "globex")?;
    ledger.keep_report(&owner, "mine", "digest", b"{}", START)?;
    ledger.keep_report(&other, "theirs", "digest", b"{}", START)?;
    ledger.keep_report("", "nobodys", "digest", b"{}", START)?;
    // A run that has claimed its row and not sealed yet: the hold ADR 0208 writes.
    Connection::open(dir.join("executor.db"))?.execute(
        "INSERT INTO reports (task_id, tenant, task_digest, report, bytes, kept_at, held) \
         VALUES ('running', ?1, 'digest', X'', 0, ?2, 1)",
        rusqlite::params![owner, i64::try_from(START.as_millis())?],
    )?;
    let (entries, _) = walked(&state, "acme")?;
    let ids: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry.get("task_id").and_then(Value::as_str))
        .collect();
    assert_eq!(ids, ["mine"]);
    let ask = |task_id: &str| {
        let body = json!({ "task_id": task_id }).to_string();
        sent(read(
            &env_of(&state, "acme"),
            &Shelves::default(),
            "acme",
            body.as_bytes(),
        ))
    };
    assert_eq!(ask("mine"), (200, b"{}".to_vec()));
    let absent = ask("nobody ran this");
    assert_eq!(absent.0, 404, "{}", String::from_utf8_lossy(&absent.1));
    for hidden in ["theirs", "nobodys", "running"] {
        assert_eq!(ask(hidden), absent, "{hidden} reads as absent");
    }
    Ok(())
}

/// What one ask is owed: the status and body.
type Owed = (u16, Vec<u8>);

/// One drawn ask: whose, which, and what it is owed.
struct Drawn {
    /// The asking tenant.
    tenant: String,
    /// The command the route would write.
    command: Vec<u8>,
    /// The status and body owed.
    owed: Owed,
}

/// One ask over `kept`: a tenant's own list, its own report, another's, or one nobody keeps.
fn draw(kept: &BTreeMap<String, Vec<Row>>, rng: &mut Seeded) -> Result<Drawn, SimError> {
    let tenant = name(rng.index(TENANTS)?);
    let own = kept.get(&tenant).ok_or(SimError::Missing("the tenant"))?;
    let kind = rng.index(4)?;
    if kind == 0 {
        let receipts: Vec<Value> = own.iter().take(PAGE).map(entry).collect();
        return Ok(Drawn {
            tenant,
            command: Ask::List.framing(b"null"),
            owed: (
                200,
                json!({ "receipts": receipts, "next": null })
                    .to_string()
                    .into_bytes(),
            ),
        });
    }
    let other = name(rng.index(TENANTS)?);
    let theirs = kept
        .get(&other)
        .ok_or(SimError::Missing("the other tenant"))?;
    let rows = if kind == 1 { own } else { theirs };
    let task_id = match rows.get(rng.index(rows.len().max(1))?) {
        Some(row) if kind != 3 => row.task_id.clone(),
        Some(_) | None => format!("nobody-{}", rng.index(1_000)?),
    };
    let owed = match own.iter().find(|row| row.task_id == task_id) {
        Some(row) => (200, row.report.clone().into_bytes()),
        None => (
            404,
            json!({ "error": "no_receipt", "detail": "no receipt of that task_id is kept" })
                .to_string()
                .into_bytes(),
        ),
    };
    Ok(Drawn {
        command: Ask::Read.framing(json!({ "task_id": task_id }).to_string().as_bytes()),
        tenant,
        owed,
    })
}

/// Every answer to `asks`, all held at once and taken by as many threads as the command
/// pool of the door runs, which all start together.
fn held_at_once(door: &Door, asks: &[Drawn]) -> Result<Vec<Owed>, SimError> {
    let next = AtomicUsize::new(0);
    let all_asking = Barrier::new(THREADS);
    let mut answered = std::thread::scope(|scope| -> Result<BTreeMap<usize, Owed>, SimError> {
        let mut pool = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let (next, all_asking) = (&next, &all_asking);
            pool.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                all_asking.wait();
                let mut mine = Vec::new();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(ask) = asks.get(index) else {
                        return mine;
                    };
                    let answer = Principal::new(&ask.tenant)
                        .and_then(|who| door.command(&ask.tenant, Some(&who), &ask.command))
                        .map(|framed| unframed(&EffectResult::Value(framed.into_boxed_slice())));
                    mine.extend(answer.map(|answer| (index, answer)));
                }
            })?);
        }
        let mut answered = BTreeMap::new();
        for worker in pool {
            match worker.join() {
                Ok(mine) => answered.extend(mine),
                Err(_panic) => return Err(SimError::Missing("an ask that did not panic")),
            }
        }
        Ok(answered)
    })?;
    (0..asks.len())
        .map(|index| {
            answered
                .remove(&index)
                .ok_or(SimError::Missing("an answer"))
        })
        .collect()
}

/// One seeded world and a thousand asks of it at once: the trace of every answer.
fn at_once(seed: u64) -> Result<Vec<u8>, SimError> {
    let mut rng = Seeded::from_seed(seed);
    let dir = scratch("larry-receipts-at-once")?;
    let state = dir.display().to_string();
    let mut kept = BTreeMap::new();
    for index in 0..TENANTS {
        let tenant = name(index);
        let count = rng.index(6)?;
        let rows = keep(&state, &tenant, count, &mut rng)?;
        kept.insert(tenant, rows);
    }
    let asks: Vec<Drawn> = (0..AT_ONCE)
        .map(|_| draw(&kept, &mut rng))
        .collect::<Result<_, _>>()?;
    let (observed, writer) = observe::start()?;
    let env = state.clone();
    let door = Door::new(
        Arc::new(move |name: &str| (name == "LARRY_STATE_DIR").then(|| env.clone())),
        Arc::clone(&observed),
    );
    let answers = held_at_once(&door, &asks)?;
    assert_eq!(
        answers.len(),
        AT_ONCE,
        "seed {seed:#x}: every ask is answered"
    );
    let mut trace = Vec::new();
    for (index, (ask, answered)) in asks.iter().zip(&answers).enumerate() {
        assert_eq!(
            answered,
            &ask.owed,
            "seed {seed:#x}, ask {index} of {}: {}",
            ask.tenant,
            String::from_utf8_lossy(&answered.1)
        );
        trace.extend_from_slice(&answered.0.to_be_bytes());
        trace.extend_from_slice(&answered.1);
    }
    writer.finish(&observed)?;
    Ok(trace)
}

#[test]
fn sim_a_thousand_asks_at_once_show_each_tenant_only_its_own() -> TestResult {
    for seed in SEEDS {
        assert_eq!(
            lgwks_std::hash::blake3(&at_once(seed)?),
            lgwks_std::hash::blake3(&at_once(seed)?),
            "seed {seed:#x} gives one trace"
        );
    }
    Ok(())
}

/// A receipt ask leases the one store connection its door holds, so a thousand asks of one
/// tenant never reopen and re-parse the schema: the door's shelf keeps the one connection the
/// first ask opened, and every later ask is answered from it (larry#910, larry#415).
#[test]
fn sim_a_receipt_ask_leases_the_doors_one_store_connection() -> TestResult {
    let dir = scratch("larry-receipts-shelved")?;
    let state = dir.display().to_string();
    let rows = {
        let (ledger, owner) = open(&state, "acme")?;
        ledger.keep_report(&owner, "kept", "digest", b"{\"kept\":true}", START)?;
        vec![Row {
            at_ms: i64::try_from(START.as_millis())?,
            task_id: String::from("kept"),
            report: String::from("{\"kept\":true}"),
        }]
    };
    let env = state.clone();
    let (observed, writer) = observe::start()?;
    let door = Door::new(
        Arc::new(move |name: &str| (name == "LARRY_STATE_DIR").then(|| env.clone())),
        Arc::clone(&observed),
    );
    let who = Principal::new("acme").ok_or(SimError::Missing("the principal"))?;
    let list_ask = Ask::List.framing(b"null");
    let read_ask = Ask::Read.framing(b"{\"task_id\":\"kept\"}");
    for round in 0..16 {
        let (status, said) = door
            .command("acme", Some(&who), &list_ask)
            .map(|framed| unframed(&EffectResult::Value(framed.into_boxed_slice())))
            .ok_or(SimError::Missing("an answer"))?;
        assert_eq!(
            status,
            200,
            "round {round}: {}",
            String::from_utf8_lossy(&said)
        );
        let page: Value = json::from_slice(&said)?;
        assert_eq!(
            page.get("receipts"),
            Some(&json!(rows.iter().map(entry).collect::<Vec<Value>>()))
        );
        let (status, said) = door
            .command("acme", Some(&who), &read_ask)
            .map(|framed| unframed(&EffectResult::Value(framed.into_boxed_slice())))
            .ok_or(SimError::Missing("an answer"))?;
        assert_eq!((status, said), (200, b"{\"kept\":true}".to_vec()));
    }
    let database = Path::new(&state).join("executor.db");
    assert_eq!(
        door.shelves().shelved(&database),
        1,
        "the asks lease the door's one connection; none opened a store of its own"
    );
    writer.finish(&observed)?;
    Ok(())
}

#[test]
fn a_store_that_is_not_there_is_a_host_fault_that_says_nothing_and_makes_nothing() -> TestResult {
    let dir = scratch("larry-receipts-no-store")?;
    let state = dir.display().to_string();
    let env = env_of(&state, "acme");
    for (answer, status, error) in [
        (
            list(&env, &Shelves::default(), "acme", b"null"),
            500,
            "host_fault",
        ),
        (
            read(&env, &Shelves::default(), "acme", br#"{"task_id":"x"}"#),
            500,
            "host_fault",
        ),
        (
            read(&env, &Shelves::default(), "acme", b"{"),
            400,
            "bad_request",
        ),
        (
            list(&env, &Shelves::default(), "acme", b"{"),
            400,
            "bad_request",
        ),
    ] {
        let (answered, said) = sent(answer);
        let said: Value = json::from_slice(&said)?;
        assert_eq!(
            (answered, said.get("error").and_then(Value::as_str)),
            (status, Some(error)),
            "{said}"
        );
        assert!(
            !said.to_string().contains(&state),
            "a host path never reaches a client: {said}"
        );
    }
    assert!(
        std::fs::read_dir(&*dir)?.next().is_none(),
        "a read made no store"
    );
    Ok(())
}
