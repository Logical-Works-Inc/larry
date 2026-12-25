//! Seeded simulations of withdrawing running tasks (larry#772, SD-4).
//!
//! Requirement proved: a tenant lists and withdraws only its own live runs; a withdrawal at any
//! point of a run keeps what ran, dispatches nothing more and rejects the receipt; and a store
//! that cannot answer ends the command. Source: OWASP ASVS 4.0.3 section 4.2.1 (access control
//! enforced at the action's boundary) and CWE-639 (one tenant naming another's record).

use std::fs::File;
use std::path::Path;

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::{Ledger, Withdrawal, running_tasks, withdraw_keyed, withdraw_task};
use crate::executor::recovery::{JOURNALS_DIR, RunLock, journal_path};
use crate::executor::sim_tree::scratch;
use crate::executor::{ExecError, Shelves, Task, identity, private_tree};
use crate::sim_error::SimError;

/// What every simulation here returns.
type TestResult = Result<(), SimError>;

/// The tenants that share one store.
const TENANTS: [&str; 5] = ["ada", "bo", "cy", "dee", "eve"];
/// Runs each tenant starts with.
const RUNS: usize = 3;
/// Seeds swept.
const SEEDS: u64 = 12;
/// Actions each seed draws.
const ACTIONS: usize = 40;

/// The settings one tenant's operator command reads.
fn operator(state: &Path, tenant: &str) -> impl Fn(&str) -> Option<String> {
    let (state, tenant) = (state.to_string_lossy().into_owned(), tenant.to_owned());
    move |name| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "LARRY_TENANT" => Some(tenant.clone()),
        _ => None,
    }
}

/// One run of the model: whose it is, its lock while it lives, and whether it was withdrawn.
struct Run {
    owner: usize,
    id: String,
    lock: Option<RunLock>,
    withdrawn: bool,
}

/// The row of the run `id` of the tenant text `tenant`.
fn row<'a>(ledger: &'a Ledger, state: &'a Path, tenant: &'a str, id: &'a str) -> Withdrawal<'a> {
    Withdrawal {
        ledger,
        state,
        tenant,
        task_id: id,
        repo: state,
    }
}

/// A drawn index below `bound`.
fn below(stream: &mut Seeded, bound: usize) -> Result<usize, SimError> {
    Ok(usize::try_from(stream.below(u64::try_from(bound)?)?)?)
}

/// Draws starts, withdrawals, kills and ends over one store and checks each against a model of
/// who runs what; returns what happened, line by line.
fn play(seed: u64) -> Result<Vec<String>, SimError> {
    let state = scratch("withdraw-state")?;
    let ledger = Ledger::open(&state)?;
    private_tree(&state, &[JOURNALS_DIR])?;
    let mut texts = Vec::new();
    for tenant in TENANTS {
        texts.push(ledger.selected_tenant(&state, &operator(&state, tenant))?.1);
    }
    let text = |owner: usize| texts.get(owner).ok_or(SimError::Missing("a tenant"));
    let mut runs = Vec::new();
    for owner in 0..TENANTS.len() {
        for number in 0..RUNS {
            let id = format!("run-{owner}-{number}");
            let lock = RunLock::take(&state, &id)?;
            row(&ledger, &state, text(owner)?, &id).begin()?;
            runs.push(Run {
                owner,
                id,
                lock,
                withdrawn: false,
            });
        }
    }
    let mut stream = Seeded::from_seed(seed);
    let mut trace = Vec::new();
    for step in 0..ACTIONS {
        let action = below(&mut stream, 5)?;
        let asker = below(&mut stream, TENANTS.len())?;
        // Half the asks name one of the asker's own runs, so both answers are common.
        let at = if below(&mut stream, 2)? == 0 {
            asker
                .saturating_mul(RUNS)
                .saturating_add(below(&mut stream, RUNS)?)
        } else {
            below(&mut stream, runs.len())?
        };
        let name = TENANTS.get(asker).ok_or(SimError::Missing("a tenant"))?;
        let run = runs.get_mut(at).ok_or(SimError::Missing("a run"))?;
        let owner = text(run.owner)?;
        match action {
            0 | 1 => {
                let marked = withdraw_task(operator(&state, name), &run.id)?;
                let wanted = run.owner == asker && run.lock.is_some();
                assert_eq!(marked, wanted, "seed {seed} step {step}: {name} {}", run.id);
                run.withdrawn |= wanted;
                trace.push(format!("{step} {name} withdraws {} {marked}", run.id));
            }
            // A killed run: its lock is free and its row is left behind.
            2 => run.lock = None,
            3 => {
                if let Some(lock) = run.lock.take() {
                    let asked = row(&ledger, &state, owner, &run.id).end()?;
                    assert_eq!(asked, run.withdrawn, "seed {seed} step {step}: {}", run.id);
                    lock.release()?;
                    trace.push(format!("{step} {} ends {asked}", run.id));
                }
            }
            // A retry of a run that is gone starts it again, not withdrawn.
            _ => {
                if run.lock.is_none() {
                    run.lock = RunLock::take(&state, &run.id)?;
                    row(&ledger, &state, owner, &run.id).begin()?;
                    run.withdrawn = false;
                }
            }
        }
        let live: Vec<Value> = runs
            .iter()
            .filter(|run| run.owner == asker && run.lock.is_some())
            .map(|run| {
                json!({"task_id": run.id, "repo": state.display().to_string(),
                       "withdrawn": run.withdrawn})
            })
            .collect();
        let listed = running_tasks(operator(&state, name))?;
        assert_eq!(
            listed,
            Value::Array(live),
            "seed {seed} step {step}: {name}"
        );
        for run in runs.iter().filter(|run| run.lock.is_some()) {
            let asked = row(&ledger, &state, text(run.owner)?, &run.id).asked()?;
            assert_eq!(asked, run.withdrawn, "seed {seed} step {step}: {}", run.id);
        }
    }
    Ok(trace)
}

/// Whatever the order of starts, kills, ends and asks, a tenant withdraws and sees only its own
/// live runs, an end says whether the run was withdrawn, and one seed gives one trace.
#[test]
fn sim_a_tenant_withdraws_only_its_own_task() -> TestResult {
    let mut taken = 0_usize;
    for seed in 0..SEEDS {
        let trace = play(seed)?;
        assert_eq!(trace, play(seed)?, "seed {seed}");
        taken = taken.saturating_add(
            trace
                .iter()
                .filter(|line| line.ends_with("true") && line.contains("withdraws"))
                .count(),
        );
    }
    assert!(taken > 0, "some withdrawal was accepted");
    Ok(())
}

/// A state directory no run made a store in lists nothing and stays without one.
#[test]
fn sim_a_question_about_running_tasks_creates_no_store() -> TestResult {
    let state = scratch("withdraw-empty")?;
    assert_eq!(running_tasks(operator(&state, "ada"))?, json!([]));
    assert!(!withdraw_task(operator(&state, "ada"), "run")?);
    assert!(!state.join("executor.db").try_exists()?);
    Ok(())
}

/// A keyed cancel withdraws the run its own tenant's submit of that document names, and
/// nothing of another tenant's: the foreign ask derives another id (larry#837, CWE-639).
/// With no store it answers `None` and makes none.
#[test]
fn sim_ledger_runs_withdraw_keyed_marks_only_its_own_tenants_run() -> TestResult {
    let state = scratch("withdraw-keyed")?;
    let shelves = Shelves::default();
    for seed in 0..8_u64 {
        let text = crate::executor::sim_tree::rooted(&format!(
            r#"{{"repo":"/tmp/r","base":"HEAD","idempotency_key":"k-{seed}","acceptance":[["true"]]}}"#
        ));
        let task = Task::parse(text.as_bytes()).map_err(ExecError::Task)?;
        if seed == 0 {
            assert_eq!(
                withdraw_keyed(&shelves, operator(&state, "ada"), &task)?,
                None
            );
            assert!(!state.join("executor.db").try_exists()?, "no store is made");
            private_tree(&state, &[JOURNALS_DIR])?;
        }
        let (ledger, tenant, owner) =
            Ledger::open_selected_on(Some(&shelves), &state, &operator(&state, "ada"))?;
        let id = identity::run_id(&task, &tenant, |_| Ok(false))?;
        let lock = RunLock::take(&state, &id)?;
        row(&ledger, &state, &owner, &id).begin()?;
        assert_eq!(
            withdraw_keyed(&shelves, operator(&state, "bo"), &task)?,
            None
        );
        assert!(
            !row(&ledger, &state, &owner, &id).asked()?,
            "seed {seed}: bo marks nothing"
        );
        let marked = withdraw_keyed(&shelves, operator(&state, "ada"), &task)?;
        assert_eq!(marked.as_deref(), Some(id.as_str()), "seed {seed}");
        assert!(
            row(&ledger, &state, &owner, &id).asked()?,
            "seed {seed}: ada's run is marked"
        );
        if let Some(lock) = lock {
            lock.release()?;
        }
    }
    Ok(())
}

/// A keyed run an earlier build filed under the unversioned digest still stands while its
/// journal is there, so a keyed cancel marks that run, as its retry would keep it (larry#497,
/// larry#837): deriving the version 8 id alone would miss a run the tenant can see.
#[test]
fn sim_ledger_runs_withdraw_keyed_marks_a_standing_unversioned_run() -> TestResult {
    let state = scratch("withdraw-keyed-legacy")?;
    let shelves = Shelves::default();
    private_tree(&state, &[JOURNALS_DIR])?;
    for seed in 0..4_u64 {
        let text = crate::executor::sim_tree::rooted(&format!(
            r#"{{"repo":"/tmp/r","base":"HEAD","idempotency_key":"legacy-{seed}","acceptance":[["true"]]}}"#
        ));
        let task = Task::parse(text.as_bytes()).map_err(ExecError::Task)?;
        let (ledger, tenant, owner) =
            Ledger::open_selected_on(Some(&shelves), &state, &operator(&state, "ada"))?;
        let legacy = identity::run_id(&task, &tenant, |_| Ok(true))?;
        assert_ne!(legacy, identity::run_id(&task, &tenant, |_| Ok(false))?);
        File::create(journal_path(&state, &legacy))?;
        let lock = RunLock::take(&state, &legacy)?;
        row(&ledger, &state, &owner, &legacy).begin()?;
        let marked = withdraw_keyed(&shelves, operator(&state, "ada"), &task)?;
        assert_eq!(marked.as_deref(), Some(legacy.as_str()), "seed {seed}");
        assert!(
            row(&ledger, &state, &owner, &legacy).asked()?,
            "seed {seed}"
        );
        if let Some(lock) = lock {
            lock.release()?;
        }
    }
    Ok(())
}

/// A task under way when its withdrawal comes.
#[cfg(unix)]
#[path = "sim_withdraw_run.rs"]
mod runs;
