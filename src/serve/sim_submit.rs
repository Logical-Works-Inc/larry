//! Seeded simulations of the submit door (larry#835, E47).
//!
//! Source: RFC 6585 section 4 (`429`), RFC 9110 sections 15.5.1, 15.5.4 and 15.5.10,
//! CWE-770 (unbounded work per caller), CWE-639 (one tenant acting as another), CWE-209
//! (an error that tells a client about the host) and the estate's rule that one seed
//! drives a schedule and the same seed gives the same trace. Requirement proved: under
//! many tenants and a thousand requests at once the caps hold and every place is given
//! back; a body the door refuses writes nothing; the answer carries the report whole or
//! says why not.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use lgwks_runtime::app::{App, Effect, EffectResult, Principal, Provider, RequestHeaders};
use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;

use super::{Ask, Door, Running, counts, failed, mount, reported, unframed};
use crate::executor::{ExecError, TaskError};
use crate::model::RouteError;
use crate::serve::{ServeError, observe};
use crate::sim_error::SimError;

/// What every test here returns.
type TestResult = Result<(), SimError>;

/// The seeds every sim sweeps.
const SEEDS: [u64; 4] = [1, 2, 0x5EED_0835, 0xDEAD_BEEF];

/// The caps ADR 0228 states, written here and not read from the code under test.
const TENANT_CAP: usize = 8;
/// The host's cap, from the same record.
const HOST_CAP: usize = 32;

/// Steps of one admission schedule.
const STEPS: usize = 4_000;

/// Tenants a schedule draws from: enough to pass the host cap with none at its own.
const TENANTS: usize = 12;

/// Requests the concurrency sim holds at once.
const AT_ONCE: usize = 1_000;

/// Hostile bodies one seed sends.
const HOSTILE: usize = 256;

/// The edge's body ceiling, 1 MiB (the lgwks_runtime app edge).
const CEILING: usize = 1024 * 1024;

/// A name for the `index`th tenant of a schedule.
fn name(index: usize) -> String {
    format!("tenant-{index}")
}

/// One seeded schedule of takes and gives against a reference that is a list of the held
/// places: the trace of every outcome.
fn schedule(seed: u64) -> Result<Vec<u8>, SimError> {
    let mut rng = Seeded::from_seed(seed);
    let mut running = Running::default();
    let mut held: Vec<String> = Vec::new();
    let mut trace = Vec::with_capacity(STEPS);
    // A few seeds draw few tenants, so the tenant cap is met; others many, so the host's is.
    let drawn = rng.index(TENANTS)?.saturating_add(1);
    for step in 0..STEPS {
        if !held.is_empty() && rng.index(5)? < 2 {
            let gone = held.swap_remove(rng.index(held.len())?);
            running.give(&gone);
            trace.push(0_u8);
        } else {
            let tenant = name(rng.index(drawn)?);
            let own = held.iter().filter(|holder| **holder == tenant).count();
            let owed = if own >= TENANT_CAP {
                Err(TENANT_CAP)
            } else if held.len() >= HOST_CAP {
                Err(HOST_CAP)
            } else {
                Ok(())
            };
            let got = running.take(&tenant);
            assert_eq!(got, owed, "seed {seed:#x}, step {step}, {tenant}");
            match got {
                Ok(()) => {
                    trace.push(1);
                    held.push(tenant);
                }
                Err(cap) => trace.push(u8::try_from(cap)?),
            }
        }
        let mut owed: BTreeMap<Box<str>, usize> = BTreeMap::new();
        for holder in &held {
            let count = owed.entry(Box::from(holder.as_str())).or_default();
            *count = count.saturating_add(1);
        }
        assert_eq!(
            (running.total, &running.by_tenant),
            (held.len(), &owed),
            "seed {seed:#x}, step {step}: the counts are the places held, and no empty entry"
        );
    }
    Ok(trace)
}

#[test]
fn sim_the_caps_hold_under_every_seeded_schedule() -> TestResult {
    for seed in (1..=64_u64).chain(SEEDS) {
        let first = schedule(seed)?;
        assert_eq!(
            lgwks_std::hash::blake3(&first),
            lgwks_std::hash::blake3(&schedule(seed)?),
            "seed {seed:#x} gives one trace"
        );
    }
    Ok(())
}

#[test]
fn sim_a_thousand_requests_at_once_take_no_more_than_the_caps() -> TestResult {
    let (observed, writer) = observe::start()?;
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let drawn = rng.index(TENANTS)?.saturating_add(1);
        let mut asking = Vec::with_capacity(AT_ONCE);
        for _ in 0..AT_ONCE {
            asking.push(name(rng.index(drawn)?));
        }
        let mut per_tenant: BTreeMap<&str, usize> = BTreeMap::new();
        for tenant in &asking {
            let count = per_tenant.entry(tenant.as_str()).or_default();
            *count = count.saturating_add(1);
        }
        // Every request is made before any place is given back, so the host fills exactly.
        let owed = per_tenant
            .values()
            .map(|&count| count.min(TENANT_CAP))
            .sum::<usize>()
            .min(HOST_CAP);
        let door = Door::new(Arc::new(|_: &str| None), Arc::clone(&observed));
        let admitted = AtomicUsize::new(0);
        let all_asked = Barrier::new(AT_ONCE);
        std::thread::scope(|scope| -> TestResult {
            for tenant in &asking {
                let (door, admitted, all_asked) = (&door, &admitted, &all_asked);
                std::thread::Builder::new().spawn_scoped(scope, move || {
                    let place = door.slot(tenant);
                    if place.is_ok() {
                        admitted.fetch_add(1, Ordering::Relaxed);
                    }
                    all_asked.wait();
                    drop(place);
                })?;
            }
            Ok(())
        })?;
        assert_eq!(
            admitted.load(Ordering::Relaxed),
            owed,
            "seed {seed:#x}: {drawn} tenants"
        );
        let left = counts(&door.running);
        assert_eq!(
            (left.total, left.by_tenant.len()),
            (0, 0),
            "seed {seed:#x}: every place is given back"
        );
    }
    writer.finish(&observed)?;
    Ok(())
}

/// A task the door would read, were nothing else wrong with the body.
fn good_task() -> Value {
    json!({ "repo": "/srv/repo", "base": "HEAD", "acceptance": [["true"]], "idempotency_key": "k" })
}

/// One hostile body of the kind `rng` draws, with the code it is owed.
fn hostile(rng: &mut Seeded) -> Result<(Vec<u8>, &'static str), SimError> {
    let far = u64::try_from(rng.index(1_000)?)?;
    let offer = |min: Value, max: Value, capabilities: Value, task: Value| {
        json!({
            "protocol": { "min": min, "max": max, "capabilities": capabilities },
            "task": task,
        })
        .to_string()
        .into_bytes()
    };
    let good = || json!(["submit_command"]);
    let one = || json!(1);
    Ok(match rng.index(12)? {
        0 => (
            json!({ "task": good_task() }).to_string().into_bytes(),
            "bad_request",
        ),
        1 => (offer(json!("1"), one(), good(), good_task()), "bad_request"),
        2 => (
            offer(
                one(),
                json!(far.saturating_add(65_536)),
                good(),
                good_task(),
            ),
            "bad_request",
        ),
        3 => (offer(one(), one(), json!(far), good_task()), "bad_request"),
        4 => (
            offer(one(), one(), json!(["submit_command", far]), good_task()),
            "bad_request",
        ),
        5 => (
            json!({ "protocol": { "min": 1, "max": 1, "capabilities": good() } })
                .to_string()
                .into_bytes(),
            "bad_request",
        ),
        6 => (
            offer(json!(far.saturating_add(2)), one(), good(), good_task()),
            "protocol",
        ),
        7 => (
            offer(
                json!(far.saturating_add(2)),
                json!(far.saturating_add(3)),
                good(),
                good_task(),
            ),
            "protocol",
        ),
        8 => (
            offer(
                one(),
                one(),
                json!([format!("capability-{far}")]),
                good_task(),
            ),
            "protocol",
        ),
        9 => (
            offer(
                one(),
                one(),
                good(),
                json!({ "repo": "/srv/repo", "base": "HEAD", "acceptance": [["true"]] }),
            ),
            "task",
        ),
        10 => (offer(one(), one(), good(), json!([far])), "task"),
        _ => (format!("{{\"protocol\": {far}").into_bytes(), "bad_request"),
    })
}

/// What `door` answers `tenant`'s `body`, asked by `asker`.
fn answer_to(
    door: &Door,
    tenant: &str,
    asker: &str,
    body: &[u8],
) -> Result<(u16, Value), SimError> {
    let who = Principal::new(asker).ok_or(SimError::Missing("a principal"))?;
    let framed = door
        .command(tenant, Some(&who), &Ask::Submit.framing(body))
        .ok_or(SimError::Missing("the door answers every command"))?;
    let (status, text) = unframed(&EffectResult::Value(framed.into_boxed_slice()));
    Ok((status, json::from_slice(&text)?))
}

#[test]
fn sim_a_hostile_body_is_refused_typed_and_writes_nothing() -> TestResult {
    let state = crate::executor::sim_tree::scratch("larry-submit-hostile")?;
    let dir = state.display().to_string();
    let (observed, writer) = observe::start()?;
    let door = Door::new(
        Arc::new(move |name: &str| (name == "LARRY_STATE_DIR").then(|| dir.clone())),
        Arc::clone(&observed),
    );
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        for case in 0..HOSTILE {
            let (body, owed) = hostile(&mut rng)?;
            let (status, answer) = answer_to(&door, "acme", "acme", &body)?;
            assert_eq!(
                (status, answer.get("error").and_then(Value::as_str)),
                (400, Some(owed)),
                "seed {seed:#x}, case {case}: {}",
                String::from_utf8_lossy(&body)
            );
        }
    }
    let (status, answer) = answer_to(&door, "acme", "globex", b"{}")?;
    assert_eq!(
        (status, answer.get("error").and_then(Value::as_str)),
        (401, Some("unauthorized")),
        "another tenant's asker is no one here"
    );
    assert_eq!(
        door.command("acme", None, &Ask::Submit.framing(b"{}"))
            .as_deref()
            .and_then(|framed| framed.get(..2)),
        Some(&401_u16.to_be_bytes()[..]),
        "and neither is nobody"
    );
    for unframed_by_the_host in [&b""[..], b"{}"] {
        assert_eq!(
            door.command("acme", None, unframed_by_the_host),
            None,
            "a command no route wrote has no answer"
        );
    }
    assert_eq!(
        door.dispatch("acme", &Effect::reply(200, Vec::new())),
        None,
        "the door answers commands and performs no other effect"
    );
    assert!(
        std::fs::read_dir(&*state)?.next().is_none(),
        "no refusal opened the store"
    );
    let counted: Value = json::from_slice(&observed.metrics("acme"))?;
    assert_eq!(
        counted
            .get("served_total")
            .and_then(|served| served.get("/tasks")),
        Some(&Value::from(
            u64::try_from(SEEDS.len().saturating_mul(HOSTILE))?.saturating_add(2)
        )),
        "every answer is counted to its tenant"
    );
    writer.finish(&observed)?;
    Ok(())
}

#[test]
fn a_report_is_answered_whole_up_to_the_edge_ceiling_and_never_cut() -> TestResult {
    let whole = vec![b'a'; CEILING];
    let answer = reported(&whole, Some("run"), Some("digest"));
    assert_eq!((answer.status, answer.body.len()), (200, CEILING));
    let over = vec![b'a'; CEILING.saturating_add(1)];
    let answer = reported(&over, Some("run"), Some("digest"));
    assert_eq!(
        (answer.status, json::from_slice::<Value>(&answer.body)?),
        (
            500,
            json!({
                "error": "report_too_large",
                "task_id": "run",
                "task_digest": "digest",
                "bytes": CEILING.saturating_add(1),
                "ceiling": CEILING,
            })
        ),
        "one byte past it is named, not cut"
    );
    Ok(())
}

#[test]
fn a_command_answer_that_is_not_framed_is_unavailable() {
    let framed = [&429_u16.to_be_bytes()[..], b"x"].concat();
    assert_eq!(
        unframed(&EffectResult::Value(framed.into_boxed_slice())),
        (429, b"x".to_vec())
    );
    for unusable in [
        EffectResult::Value(Box::from(&b"x"[..])),
        EffectResult::Unavailable,
    ] {
        assert_eq!(unframed(&unusable).0, 503, "{unusable:?}");
    }
}

#[test]
fn each_executor_refusal_has_its_status_and_a_host_fault_says_nothing() -> TestResult {
    let repo = || PathBuf::from("/srv/repo");
    let secret = "/var/lib/larry/executor.db";
    let cases = [
        (ExecError::StillRunning, 409, "still_running"),
        (ExecError::Route(RouteError::NoRoute), 409, "no_route"),
        (ExecError::Route(RouteError::BadUrl), 500, "host_fault"),
        (
            ExecError::PastCeiling {
                what: "shell",
                value: String::from("fish"),
                ceiling: String::from("sh"),
            },
            403,
            "past_ceiling",
        ),
        (
            ExecError::RepoNotAllowed { repo: repo() },
            403,
            "repository_refused",
        ),
        (
            ExecError::RepoPath {
                repo: repo(),
                cause: std::io::Error::other("gone"),
            },
            403,
            "repository_refused",
        ),
        (
            ExecError::RepoInsideState { repo: repo() },
            403,
            "repository_refused",
        ),
        (
            ExecError::NotARepo { repo: repo() },
            403,
            "repository_refused",
        ),
        (
            ExecError::BadBase {
                base: String::from("nowhere"),
            },
            403,
            "repository_refused",
        ),
        (
            ExecError::ReportQuota {
                name: "report_rows",
                limit: 1,
            },
            429,
            "report_quota",
        ),
        (ExecError::Task(TaskError::NotAnObject), 400, "task"),
        (
            ExecError::StateDir(std::io::Error::other(secret)),
            500,
            "host_fault",
        ),
    ];
    for (cause, status, error) in cases {
        let answer = failed("acme", &cause);
        let said: Value = json::from_slice(&answer.body)?;
        assert_eq!(
            (answer.status, said.get("error").and_then(Value::as_str)),
            (status, Some(error)),
            "{cause}"
        );
        assert!(
            !said.to_string().contains(secret),
            "a host path never reaches a client: {said}"
        );
    }
    Ok(())
}

#[test]
fn the_mounted_route_passes_the_apps_own_check() -> TestResult {
    let (observed, writer) = observe::start()?;
    let app = App::new("larry").authenticate(|_: &str, _: &RequestHeaders<'_>| None);
    mount(app, |_: &str| None, &observed)
        .check()
        .map_err(ServeError::Host)?;
    writer.finish(&observed)?;
    Ok(())
}
