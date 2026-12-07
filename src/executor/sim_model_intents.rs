//! Seeded simulations of a briefed task's model calls as effects (larry#769, SD-4).
//!
//! Requirement proved: each completion is its own effect, whose intent is durable before the
//! request leaves; a withdrawal named for one call sends neither it nor any later one; and the
//! journal a kill -9 leaves during a call restores with the finished calls completed, the open
//! one unknown and no later one. Several tenants run at once, each over its own state directory.
//! Source: OWASP ASVS 4.0.3 section 4.2.1 (access control enforced at the action's boundary)
//! and CWE-367 (the check and the use are one step).

use std::ffi::OsString;
use std::sync::Mutex;

use crate::contracts::state::RunState;
use crate::runtime::projection::{FoldProjection, ProjectionBackend as _};
use crate::runtime::restore;
use lgwks_std::json::{Value, json};

use super::super::owner::TaskOwner;
use super::super::{lease_start, task_settings, with_expiry};
use crate::executor::recovery::JOURNALS_DIR;
use crate::executor::sim_gateway::{Reply, StubGateway, TestResult};
use crate::executor::sim_tree::{Scratch, Shape, key_file, origin, path_env, scratch};
use crate::executor::{Settings, Task, execute, identity};

/// Seeds each simulation sweeps.
pub(super) const SEEDS: u64 = 4;
/// Tenants that run at once under each seed.
const TENANTS: u64 = 3;

/// One journal as it was on disk while a request waited for its reply.
type Image = (OsString, Vec<u8>);

/// What one briefed task of one tenant left behind.
struct Ran {
    /// The tenant's state directory.
    state: Scratch,
    /// The folder its repository is under.
    root: Scratch,
    /// The settings it ran with.
    settings: Settings,
    /// The sealed report.
    report: Value,
    /// How many requests the gateway answered.
    requests: usize,
    /// The journal while request `cut` waited, when one was asked for.
    image: Option<Image>,
}

/// A task writing `files` new files and running `acceptance`, under the host fence action
/// `fence`, copying its journal while the request at `cut` waits.
fn run(
    seed: u64,
    files: usize,
    acceptance: &str,
    fence: Option<String>,
    cut: Option<usize>,
) -> TestResult<Ran> {
    let (state, root) = (scratch("model-state")?, scratch("model-root")?);
    let gateway = StubGateway::bind()?;
    let key = key_file(&state)?.display().to_string();
    let table = [
        (
            "LARRY_STATE_DIR",
            Some(state.to_string_lossy().into_owned()),
        ),
        ("PATH", Some(path_env()?)),
        ("LARRY_JOURNAL_KEY_FILE", Some(key)),
        ("LARRY_MODEL_URL", Some(gateway.url().to_owned())),
        ("LARRY_MODEL", Some(String::from("sim-intent"))),
        ("LARRY_MODEL_KEY", Some(String::from("sim-intent-key"))),
        ("LARRY_MODEL_ATTEMPTS", Some(String::from("1"))),
        ("LARRY_FENCE_CONTROL", fence),
    ];
    let settings = Settings::from_env(move |name| {
        table
            .iter()
            .find(|entry| entry.0 == name)
            .and_then(|entry| entry.1.clone())
    })?;
    let made = origin(&settings, &root, seed, Shape::Git)?;
    let names: Vec<String> = (0..files).map(|at| format!("\"n{at}.txt\"")).collect();
    let text = format!(
        r#"{{"repo":"{}","base":"HEAD","goal":"write the notes","files":[{}],"acceptance":{acceptance}}}"#,
        made.dir.display(),
        names.join(",")
    );
    let task = Task::parse(text.as_bytes())?;
    let replies = (0..files)
        .map(|at| Reply::Said(format!("note {at} of seed {seed}")))
        .collect();
    let held: Mutex<Option<std::io::Result<Image>>> = Mutex::new(None);
    let journals = state.join(JOURNALS_DIR);
    let seeing = |at: usize| {
        if Some(at) != cut {
            return;
        }
        let image = journal_in(&journals);
        match held.lock() {
            Ok(mut slot) => *slot = Some(image),
            Err(poisoned) => *poisoned.into_inner() = Some(image),
        }
    };
    let (report, requests) = gateway.serve_while_seeing(replies, seeing, || {
        Ok(execute(&task, &settings)?.json().clone())
    })?;
    let image = held
        .into_inner()
        .map_err(|poisoned| format!("the journal copy was poisoned: {poisoned}"))?
        .transpose()?;
    Ok(Ran {
        state,
        root,
        settings,
        report,
        requests: requests.len(),
        image,
    })
}

/// The one running journal in `journals`: its name and its bytes.
fn journal_in(journals: &std::path::Path) -> std::io::Result<Image> {
    for entry in std::fs::read_dir(journals)? {
        let path = entry?.path();
        if path.extension().is_some_and(|kind| kind == "journal")
            && let Some(name) = path.file_name()
        {
            return Ok((name.to_owned(), std::fs::read(&path)?));
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::NotFound))
}

/// The state each effect of the journal at `path` restores to after one tick, named by what
/// follows the task id in its own id (empty for the task's effect).
pub(super) fn restored_states(
    settings: &Settings,
    repo: &std::path::Path,
    path: &std::path::Path,
    effects: &[String],
) -> TestResult<Vec<Option<RunState>>> {
    let task_id = path
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or("a task id")?;
    let clock = crate::runtime::live_clock()?;
    let runtime = with_expiry(task_settings(&settings.policy), lease_start(&clock)?)?;
    let owner = TaskOwner {
        repo,
        tenant: crate::executor::prepared::prepare(settings)?.tenant,
        epoch: runtime.security_epoch,
        next: std::rc::Rc::default(),
    };
    let journal = settings.host_key()?.open(path, runtime.journal_capacity)?;
    let mut restored = restore::<FoldProjection, _>(runtime, owner, clock, journal)?;
    restored.tick()?;
    let mut states = Vec::with_capacity(effects.len());
    for effect in effects {
        let id = format!("{task_id}{effect}");
        states.push(restored.projection().run_state(identity::ids_of(&id)?.0));
    }
    Ok(states)
}

/// What `count` effects restore to when the journal was cut while the one at `cut` ran: the
/// earlier ones completed, that one unknown and no later one.
pub(super) fn cut_at(cut: usize, count: usize) -> Vec<Option<RunState>> {
    (0..count)
        .map(|at| match at.cmp(&cut) {
            std::cmp::Ordering::Less => Some(RunState::Completed),
            std::cmp::Ordering::Equal => Some(RunState::OutcomeUnknown),
            std::cmp::Ordering::Greater => None,
        })
        .collect()
}

/// Runs `case` for every tenant of `seed` at once.
pub(super) fn tenants(seed: u64, case: impl Fn(u64) -> TestResult + Sync) -> TestResult {
    let case = &case;
    std::thread::scope(|owner| {
        let mut running = Vec::new();
        for tenant in 0..TENANTS {
            let drawn = seed.wrapping_mul(TENANTS).wrapping_add(tenant);
            running.push(owner.spawn(move || case(drawn)));
        }
        for handle in running {
            handle
                .join()
                .map_err(|panic| format!("a tenant's run panicked: {panic:?}"))??;
        }
        Ok(())
    })
}

/// How many files the task of `drawn` writes, two to four, and one of their places.
fn shape(drawn: u64) -> TestResult<(usize, usize)> {
    let files = usize::try_from(drawn.checked_rem(3).ok_or("a count")?)?.saturating_add(2);
    let place = usize::try_from(drawn)?
        .checked_rem(files)
        .ok_or("a place")?;
    Ok((files, place))
}

/// The members of the array `key` of `report`.
fn array<'report>(report: &'report Value, key: &str) -> TestResult<&'report Vec<Value>> {
    Ok(report
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{key} is no array: {report}"))?)
}

/// A withdrawal named for one model call sends the calls before it and nothing of it or after:
/// no later request leaves, no command starts, and the rejected report names the withdrawal
/// beside the records of the files already written.
#[test]
fn sim_a_withdrawal_between_two_model_calls_sends_no_further_request() -> TestResult {
    for seed in 0..SEEDS {
        tenants(seed, |drawn| {
            let (files, at) = shape(drawn)?;
            let ran = run(
                drawn,
                files,
                r#"[["touch","accepted"]]"#,
                Some(format!("revoke-model:{at}")),
                None,
            )?;
            let report = &ran.report;
            assert_eq!(ran.requests, at, "seed {drawn}: {report}");
            let written: Vec<Value> = array(report, "authored")?
                .iter()
                .filter_map(|record| record.get("path").cloned())
                .collect();
            let before: Vec<Value> = (0..at).map(|file| json!(format!("n{file}.txt"))).collect();
            assert_eq!(written, before, "seed {drawn}: {report}");
            assert!(
                array(report, "results")?.is_empty(),
                "seed {drawn}: {report}"
            );
            assert_eq!(
                report.get("accepted").and_then(Value::as_bool),
                Some(false),
                "seed {drawn}: {report}"
            );
            let diff = report.get("diff").and_then(Value::as_str).ok_or("a diff")?;
            for file in 0..files {
                assert_eq!(
                    diff.contains(&format!("b/n{file}.txt")),
                    file < at,
                    "seed {drawn}: {diff}"
                );
            }
            assert!(!diff.contains("b/accepted"), "seed {drawn}: {diff}");
            assert!(
                array(report, "denied")?
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|line| line.contains("revoked by name")),
                "seed {drawn}: {report}"
            );
            Ok(())
        })?;
    }
    Ok(())
}

/// The journal a kill -9 leaves while a request waits restores with the task's own effect and
/// every earlier call completed, the waiting call unknown (its intent was durable before the
/// request left) and no later effect at all.
#[test]
fn sim_a_journal_cut_during_a_model_call_restores_its_finished_calls() -> TestResult {
    for seed in 0..SEEDS {
        tenants(seed, |drawn| {
            let (files, cut) = shape(drawn)?;
            let ran = run(drawn, files, r#"[["true"]]"#, None, Some(cut))?;
            assert_eq!(ran.requests, files, "seed {drawn}: {}", ran.report);
            let (name, bytes) = ran.image.ok_or("the journal was copied")?;
            let copy = ran.state.join("cut");
            std::fs::create_dir_all(&copy)?;
            let path = copy.join(&name);
            std::fs::write(&path, bytes)?;
            let mut effects = vec![String::new()];
            effects.extend((0..files).map(|call| format!("/model/{call}")));
            effects.push(String::from("/command/0"));
            // The task's own effect stands before the calls, and the command after them.
            let wanted = cut_at(cut.saturating_add(1), effects.len());
            assert_eq!(
                restored_states(&ran.settings, &ran.root, &path, &effects)?,
                wanted,
                "seed {drawn}: a cut at call {cut} of {files}"
            );
            Ok(())
        })?;
    }
    Ok(())
}

/// The largest task a document may carry, 64 files, 16 commands, 8 numbers, 16 journeys and a
/// mutation run, is admitted whole: the run's budget covers every one of its effects.
#[test]
fn sim_the_largest_brief_task_is_admitted_whole() -> TestResult {
    let commands = [r#"["true"]"#; 16].join(",");
    let number = r#"{"claim":"speed","name":"n","command":["true"]}"#;
    let numbers = [number; 8].join(",");
    let proof = format!(
        r#"{{"journeys":[{commands}],"numbers":[{numbers}],"mutants":{{"command":["true"],"outcomes":"outcomes.json"}}}}"#
    );
    let acceptance = format!(r#"[{commands}],"proof":{proof}"#);
    let ran = run(1, 64, &acceptance, None, None)?;
    assert_eq!(ran.requests, 64, "{}", ran.report);
    assert_eq!(array(&ran.report, "authored")?.len(), 64);
    let proven = ran.report.get("proof").ok_or("a proof member")?;
    assert_eq!(array(proven, "journeys")?.len(), 16, "{proven}");
    assert_eq!(array(proven, "numbers")?.len(), 8, "{proven}");
    assert_eq!(array(&ran.report, "results")?.len(), 16, "{}", ran.report);
    assert_eq!(
        ran.report.get("accepted").and_then(Value::as_bool),
        Some(true),
        "{}",
        ran.report
    );
    Ok(())
}
