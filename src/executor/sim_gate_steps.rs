//! Seeded simulations of one run's effects on an injected clock (larry#768, SD-4).
//!
//! Requirement proved: each effect after a run's first is admitted under its own lease, its own
//! operation and the policy; a withdrawal named for one effect runs nothing of it; and one seed
//! gives one trace. Source: OWASP ASVS 4.0.3 section 4.2.1 (access control enforced at the
//! action's boundary) and CWE-367 (the check and the use are one step).

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use crate::contracts::authority::Scope;
use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::json::Value;
use lgwks_std::seeded::Seeded;

use super::steps::{Commands, Reach, Spec};
use super::{Gate, Record, Subject, admit_then, isolated_scopes, required_scopes, task_settings};
use crate::executor::body::{TaskRun, finish_task, prepare_task};
use crate::executor::fence_control::FenceControl;
use crate::executor::prepared::prepare;
use crate::executor::receipt::{Seal, seeded_key};
use crate::executor::sim_tree::{Shape, origin, scratch, settings};
use crate::executor::{ConfineError, ExecError, Platform, Report, Task, Watch, identity};
use crate::sim_error::SimError;

/// The model calls of a briefed task, each its own effect (larry#769).
#[path = "sim_model_intents.rs"]
mod model_intents;

/// The proof commands of a task, each its own effect (larry#770).
#[path = "sim_proof_intents.rs"]
mod proof_intents;

/// What every simulation here returns.
type TestResult = Result<(), SimError>;

/// Seeds each simulation sweeps.
const SEEDS: u64 = 12;

/// The effects one seeded run submits after its first.
const LATER: usize = 3;

/// What one seeded run observed.
struct Observed {
    /// One line per later effect submitted, in submission order.
    lines: Vec<String>,
    /// How many of the later effects' works ran.
    ran: u32,
}

/// Runs one gated run whose first effect and every later one move the virtual clock past the
/// admission lease by a drawn step, under `withdrawn`, and returns what the later effects came to.
fn run_effects(seed: u64, withdrawn: Option<usize>) -> Result<Observed, SimError> {
    let (state, root) = (scratch("steps-state")?, scratch("steps-root")?);
    let mut settings = settings(&state, None)?;
    settings.fence_control = withdrawn.map(FenceControl::RevokeAfter);
    let made = origin(&settings, &root, 2, Shape::Git)?;
    let prepared = prepare(&settings)?;
    let mut stream = Seeded::from_seed(seed);
    let clock = Clock::virtual_at(Duration::from_secs(1_700_000_000_u64.saturating_add(seed)));
    let lease = task_settings(&settings.policy).lease;
    let mut steps = Vec::new();
    for _ in 0..=LATER {
        let past = Duration::from_secs(stream.below(600)?.saturating_add(1));
        steps.push(lease.saturating_add(past));
    }
    let id = format!("steps-{seed}");
    let ran = Rc::new(Cell::new(0_u32));
    let mut lines = Vec::new();
    let first = *steps.first().ok_or(SimError::Missing("a first step"))?;
    let moved = clock.clone();
    let subject = Subject {
        required: isolated_scopes(),
        path: &made.dir,
        bytes: b"document",
    };
    let gate = Gate {
        settings: &settings,
        task_id: &id,
        task_digest: "digest",
        tenant: prepared.tenant,
        seal: Seal {
            id: prepared.seal_id,
            key: &prepared.seal_key,
        },
        clock: clock.clone(),
        withdrawal: None,
        record: None,
    };
    admit_then(
        subject,
        gate,
        move || {
            Ok(moved
                .advance(first)
                .err()
                .map(|refused| refused.to_string()))
        },
        |first_refused, commands: &mut Commands<'_, '_>| {
            lines.extend(first_refused);
            for ordinal in 0..LATER {
                let (clock, ran) = (clock.clone(), Rc::clone(&ran));
                let step = steps.get(ordinal.saturating_add(1)).copied();
                let spec = Spec::command(
                    &id,
                    ordinal,
                    BTreeSet::from([Scope::ProcessSpawn]),
                    vec![0; ordinal.saturating_add(1)],
                );
                let reach = commands.effect(spec, move || {
                    ran.set(ran.get().saturating_add(1));
                    let refused = step.and_then(|step| clock.advance(step).err());
                    Ok(match refused {
                        Some(refused) => refused.to_string(),
                        None => format!("ran {ordinal}"),
                    })
                })?;
                match reach {
                    Reach::Ran(line) => lines.push(line),
                    Reach::Refused(line) => {
                        lines.push(line);
                        break;
                    }
                }
            }
            let key = seeded_key(&mut Seeded::from_seed(seed));
            Ok(Report::sealed(lgwks_std::json::json!({}), &key, 1))
        },
    )?;
    Ok(Observed {
        lines,
        ran: ran.get(),
    })
}

/// However long an earlier effect took, the next is admitted under a lease that starts when it is
/// asked for, and one seed gives one trace.
#[test]
fn sim_each_effect_is_admitted_under_its_own_lease() -> TestResult {
    for seed in 0..SEEDS {
        let observed = run_effects(seed, None)?;
        assert_eq!(observed.lines, ["ran 0", "ran 1", "ran 2"], "seed {seed}");
        assert_eq!(observed.ran, 3, "seed {seed}");
        assert_eq!(
            run_effects(seed, None)?.lines,
            observed.lines,
            "seed {seed}: one seed, one trace"
        );
    }
    Ok(())
}

/// A withdrawal named for one later effect runs the ones before it, nothing of it, and nothing
/// after.
#[test]
fn sim_a_withdrawn_effect_runs_nothing_of_itself_or_after() -> TestResult {
    for seed in 0..SEEDS {
        let at = usize::try_from(seed)?
            .checked_rem(LATER)
            .ok_or(SimError::Missing("a place"))?;
        let observed = run_effects(seed, Some(at))?;
        assert_eq!(observed.ran, u32::try_from(at)?, "seed {seed}");
        assert_eq!(
            observed.lines.len(),
            at.saturating_add(1),
            "seed {seed}: {:?}",
            observed.lines
        );
        assert!(
            observed
                .lines
                .last()
                .is_some_and(|line| line.contains("revoked by name")),
            "seed {seed}: {:?}",
            observed.lines
        );
    }
    Ok(())
}

/// Runs a task of `acceptance` commands under a deadline of `deadline_ms` on a virtual clock
/// that each finished command moves by `per_command`, and returns the sealed report's body.
fn run_to_deadline(
    acceptance: &str,
    deadline_ms: u64,
    per_command: Duration,
) -> Result<Value, SimError> {
    let (state, root) = (scratch("steps-deadline")?, scratch("steps-deadline-root")?);
    let settings = settings(&state, None)?;
    let made = origin(&settings, &root, 2, Shape::Git)?;
    let prepared = prepare(&settings)?;
    let text = format!(
        r#"{{"repo":"{}","base":"HEAD","deadline_ms":{deadline_ms},"acceptance":{acceptance}}}"#,
        made.dir.display()
    );
    let task = Task::parse(text.as_bytes()).map_err(ExecError::Task)?;
    let task_id = identity::run_id(&task, &prepared.tenant, |_| Ok(false))?;
    let limits = settings.ceilings.limits(&task, settings.timeout)?;
    let clock = Clock::virtual_at(Duration::from_secs(1_700_000_000));
    let stopped = Cell::new(false);
    let moved = |_: usize, _: usize| stopped.set(clock.advance(per_command).is_err());
    let run = TaskRun {
        task: &task,
        repository: &made.dir,
        settings: &settings,
        task_id: &task_id,
        limits,
        prepared: &prepared,
        watch: Watch {
            ran: &moved,
            ..Watch::unwatched()
        },
    };
    let gate = Gate {
        settings: &settings,
        task_id: &task_id,
        task_digest: "digest",
        tenant: prepared.tenant,
        seal: prepared.seal(),
        clock: crate::runtime::live_clock().map_err(ExecError::Gate)?,
        withdrawal: None,
        record: None,
    };
    let subject = Subject {
        required: required_scopes(&task),
        path: &made.dir,
        bytes: task.bytes(),
    };
    let report = admit_then(
        subject,
        gate,
        || prepare_task(Platform::host(), run, &clock),
        |stage, commands| finish_task(run, stage, commands),
    )?;
    assert!(!stopped.get(), "the virtual clock moved");
    Ok(report.json().clone())
}

/// How many results `report` keeps and whether it names a spent deadline.
fn kept(report: &Value) -> (Option<usize>, bool) {
    (
        report
            .get("results")
            .and_then(Value::as_array)
            .map(Vec::len),
        report.get("deadline_passed").is_some(),
    )
}

/// A deadline spent between two commands, and one that ends a command, each seal the spent
/// deadline with every result so far, and no later command starts (larry#439).
#[test]
fn sim_a_spent_deadline_seals_what_ran() -> TestResult {
    let between = run_to_deadline(r#"[["true"],["true"]]"#, 60_000, Duration::from_secs(3_600))?;
    assert_eq!(kept(&between), (Some(1), true), "{between}");
    // The clock stands still, so the second command's timeout is cut to the whole deadline.
    let during = run_to_deadline(
        r#"[["true"],["sleep","30"],["true"]]"#,
        3_000,
        Duration::ZERO,
    )?;
    assert_eq!(kept(&during), (Some(2), true), "{during}");
    Ok(())
}

/// A plan is an effect only for the commands it starts: one of claims alone has none, so a
/// withdrawal after the last acceptance command finds nothing to refuse and the claims are
/// sealed, while a journey there is refused (larry#770).
#[test]
fn a_proof_plan_of_claims_alone_is_no_effect() -> TestResult {
    for (proof, refused) in [
        (r#"{"claims":["speed"]}"#, false),
        (r#"{"journeys":[["true"]],"claims":["speed"]}"#, true),
    ] {
        let (state, root) = (scratch("steps-claims")?, scratch("steps-claims-root")?);
        let mut settings = settings(&state, None)?;
        settings.fence_control = Some(FenceControl::RevokeAfter(1));
        let made = origin(&settings, &root, 2, Shape::Git)?;
        let text = format!(
            r#"{{"repo":"{}","base":"HEAD","acceptance":[["true"]],"proof":{proof}}}"#,
            made.dir.display()
        );
        let task = Task::parse(text.as_bytes()).map_err(ExecError::Task)?;
        let report = crate::executor::execute(&task, &settings)?.json().clone();
        assert_eq!(report.get("proof").is_none(), refused, "{proof}: {report}");
        let denied = report.get("denied").and_then(Value::as_array);
        assert_eq!(
            denied.is_some_and(|lines| !lines.is_empty()),
            refused,
            "{proof}: {report}"
        );
    }
    Ok(())
}

/// A keyed run's body runs once (larry#834). A retry that claimed before the first run ended
/// reaches the gate after it: the report is read again under the lock and answers. When the
/// store refused to keep that report, the journal the run kept answers instead. Which of the
/// two a seed meets, and how often it retries, is drawn from the seed.
#[test]
fn sim_a_keyed_body_runs_once_whatever_the_store_refuses() -> TestResult {
    for seed in 0..SEEDS {
        let (state, root) = (scratch("steps-keyed")?, scratch("steps-keyed-root")?);
        let settings = settings(&state, None)?;
        let made = origin(&settings, &root, 2, Shape::Git)?;
        let prepared = prepare(&settings)?;
        let mut stream = Seeded::from_seed(seed);
        let refused = stream.below(2)? == 0;
        let store =
            Connection::open(settings.state_dir().join("executor.db")).map_err(ExecError::Sql)?;
        if refused {
            store
                .execute_batch(
                    "CREATE TRIGGER full_disk BEFORE UPDATE OF report ON reports \
                     BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END;",
                )
                .map_err(ExecError::Sql)?;
            // The claim's hold is what the refused write would have filled.
            let limit = crate::executor::MAX_REPORT_BYTES;
            let now = Duration::from_secs(1_700_000_000);
            prepared.ledger.claim_report(
                &prepared.tenant_text,
                "steps-keyed",
                "digest",
                prepared.limits,
                now,
                limit,
            )?;
        }
        let clock = Clock::virtual_at(Duration::from_secs(1_700_000_000));
        let ran = Cell::new(0_u32);
        let attempt = || -> Result<Report, ExecError> {
            let gate = Gate {
                settings: &settings,
                task_id: "steps-keyed",
                task_digest: "digest",
                tenant: prepared.tenant,
                seal: prepared.seal(),
                clock: crate::runtime::live_clock().map_err(ExecError::Gate)?,
                withdrawal: None,
                record: Some(Record {
                    ledger: &prepared.ledger,
                    tenant: &prepared.tenant_text,
                    clock: &clock,
                    settle_own: false,
                }),
            };
            let subject = Subject {
                required: isolated_scopes(),
                path: &made.dir,
                bytes: b"document",
            };
            let seal = prepared.seal();
            admit_then(
                subject,
                gate,
                || {
                    ran.set(ran.get().saturating_add(1));
                    Ok(())
                },
                |(), _: &mut Commands<'_, '_>| {
                    Ok(Report::sealed(
                        lgwks_std::json::json!({"task_id": "steps-keyed", "seed": seed}),
                        seal.key,
                        seal.id,
                    ))
                },
            )
        };
        let first = attempt();
        assert_eq!(first.is_err(), refused, "seed {seed}");
        if refused {
            store
                .execute_batch("DROP TRIGGER full_disk;")
                .map_err(ExecError::Sql)?;
        }
        for _ in 0..=stream.below(3)? {
            let retry = attempt()?;
            if let Ok(ref kept) = first {
                assert_eq!(retry.bytes(), kept.bytes(), "seed {seed}");
            } else {
                assert!(!retry.accepted(), "seed {seed}: {}", retry.json());
            }
        }
        assert_eq!(ran.get(), 1, "seed {seed}: refused={refused}");
    }
    Ok(())
}

/// A later effect the policy does not cover is refused by name before any tick, and one already
/// recorded under its id answers from the journal; neither runs its work.
#[test]
fn a_later_effect_is_refused_by_policy_and_never_run_twice() -> TestResult {
    let (state, root) = (scratch("steps-refused")?, scratch("steps-refused-root")?);
    let settings = settings(&state, None)?;
    let made = origin(&settings, &root, 2, Shape::Git)?;
    let prepared = prepare(&settings)?;
    let ran = Rc::new(Cell::new(0_u32));
    let mut lines = Vec::new();
    let subject = Subject {
        required: isolated_scopes(),
        path: &made.dir,
        bytes: b"document",
    };
    let gate = Gate {
        settings: &settings,
        task_id: "steps-refused",
        task_digest: "digest",
        tenant: prepared.tenant,
        seal: Seal {
            id: prepared.seal_id,
            key: &prepared.seal_key,
        },
        clock: crate::runtime::live_clock().map_err(ExecError::Gate)?,
        withdrawal: None,
        record: None,
    };
    admit_then(
        subject,
        gate,
        || Ok(()),
        |(), commands: &mut Commands<'_, '_>| {
            for (ordinal, scope) in [
                (0, Scope::ModelCommand),
                (1, Scope::ProcessSpawn),
                (1, Scope::ProcessSpawn),
            ] {
                let ran = Rc::clone(&ran);
                let spec = Spec::command(
                    "steps-refused",
                    ordinal,
                    BTreeSet::from([scope]),
                    b"argv".to_vec(),
                );
                let reach = commands.effect(spec, move || {
                    ran.set(ran.get().saturating_add(1));
                    Ok::<(), ExecError>(())
                })?;
                lines.push(match reach {
                    Reach::Ran(()) => String::from("ran"),
                    Reach::Refused(line) => line,
                });
            }
            let key = seeded_key(&mut Seeded::from_seed(7));
            Ok(Report::sealed(lgwks_std::json::json!({}), &key, 1))
        },
    )?;
    assert_eq!(
        lines.first().map(String::as_str),
        Some("gate: policy_refuses: model.command")
    );
    assert_eq!(lines.get(1).map(String::as_str), Some("ran"));
    assert!(
        lines.get(2).is_some_and(|line| line.contains("recorded")),
        "{lines:?}"
    );
    assert_eq!(ran.get(), 1, "the work ran once");
    Ok(())
}

/// A task prepared for Windows is refused before the clone, a command or the model, whether or
/// not its settings opened it: an unconfined run is never what is left when confinement is not
/// there (larry#962).
#[test]
fn sim_a_task_on_windows_is_refused_before_its_clone() -> TestResult {
    let (state, root) = (scratch("steps-windows")?, scratch("steps-windows-root")?);
    let mut settings = settings(&state, None)?;
    let made = origin(&settings, &root, 2, Shape::Git)?;
    let prepared = prepare(&settings)?;
    let clock = Clock::virtual_at(Duration::from_secs(1_700_000_000));
    for seed in 0..16 {
        let mut rng = Seeded::from_seed(seed);
        settings.open = rng.below(2)? == 0;
        let mark = root.join("ran");
        let text = format!(
            r#"{{"repo":"{}","base":"HEAD","network":{},"acceptance":[["touch","{}"]]}}"#,
            made.dir.display(),
            rng.below(2)? == 0,
            mark.display()
        );
        let task = Task::parse(text.as_bytes()).map_err(ExecError::Task)?;
        let task_id = identity::run_id(&task, &prepared.tenant, |_| Ok(false))?;
        let limits = settings.ceilings.limits(&task, settings.timeout)?;
        let run = TaskRun {
            task: &task,
            repository: &made.dir,
            settings: &settings,
            task_id: &task_id,
            limits,
            prepared: &prepared,
            watch: Watch::unwatched(),
        };
        let refused = prepare_task(Platform::Windows, run, &clock);
        assert!(
            matches!(
                refused,
                Err(ExecError::Confine(ConfineError::Unsupported {
                    platform: "windows"
                }))
            ),
            "seed {seed}, open {}: {:?}",
            settings.open,
            refused.err()
        );
        assert!(
            !state.join("ws").join(&task_id).exists() && !mark.exists(),
            "seed {seed}: no clone and no command"
        );
    }
    Ok(())
}
