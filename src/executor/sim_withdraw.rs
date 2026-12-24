//! Seeded simulations of withdrawing running tasks (larry#772, SD-4).
//!
//! Requirement proved: a tenant lists and withdraws only its own live runs; a withdrawal at any
//! point of a run keeps what ran, dispatches nothing more and rejects the receipt; and a store
//! that cannot answer ends the command. Source: OWASP ASVS 4.0.3 section 4.2.1 (access control
//! enforced at the action's boundary) and CWE-639 (one tenant naming another's record).

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::{Ledger, WITHDRAWN, Withdrawal, running_tasks, withdraw_keyed, withdraw_task};
use crate::executor::body::{TaskRun, finish_task, prepare_task};
use crate::executor::gate::{Gate, Subject, admit_then, required_scopes};
use crate::executor::prepared::prepare;
use crate::executor::recovery::{JOURNALS_DIR, RunLock, journal_path};
use crate::executor::sim_tree::{Scratch, Shape, origin, path_env, scratch, settings};
use crate::executor::{
    ExecError, Place, Platform, RunHooks, Settings, Shelves, Task, Watch, identity, private_tree,
    run_command,
};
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
        let text = format!(
            r#"{{"repo":"/r","base":"HEAD","idempotency_key":"k-{seed}","acceptance":[["true"]]}}"#
        );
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
        let text = format!(
            r#"{{"repo":"/r","base":"HEAD","idempotency_key":"old-{seed}","acceptance":[["true"]]}}"#
        );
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

/// Settings that run commands open, so a command reaches a fifo and a marker outside its tree.
/// The start names the key file beside its own tree (larry#913).
fn open_settings(state: &Path) -> Result<Settings, SimError> {
    let (state, path) = (state.to_string_lossy().into_owned(), path_env()?);
    let key = crate::executor::sim_tree::key_file(Path::new(&state))?
        .display()
        .to_string();
    Ok(Settings::from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "PATH" => Some(path.clone()),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        "LARRY_EXEC_OPEN" => Some(String::from("1")),
        "LARRY_EXEC_TIMEOUT_MS" => Some(String::from("60000")),
        _ => None,
    })?)
}

/// The store's own tenant text, the one a run of `ledger` is listed under.
fn own(ledger: &Ledger, state: &Path) -> Result<String, ExecError> {
    Ok(ledger.selected_tenant(state, &|_: &str| None)?.1)
}

/// What one gated run is given beside its task.
struct World {
    state: Scratch,
    root: Scratch,
    outside: Scratch,
    /// The asks after which its owner cancels it, `None` for never.
    cancel_after: Option<usize>,
}

impl World {
    fn new() -> Result<Self, SimError> {
        Ok(Self {
            state: scratch("withdraw-run-state")?,
            root: scratch("withdraw-run-root")?,
            outside: scratch("withdraw-run-outside")?,
            cancel_after: None,
        })
    }

    /// Makes every checkout run a filter that is `script`, as a repository's own may.
    fn filtered(&self, script: &str) -> Result<(), SimError> {
        let attributes = self.outside.join("attributes");
        std::fs::write(&attributes, "* filter=hang\n")?;
        let config = format!(
            "[core]\n\tattributesFile = {}\n[filter \"hang\"]\n\tsmudge = \"{script}\"\n",
            attributes.display()
        );
        Ok(std::fs::write(self.outside.join("hang.gitconfig"), config)?)
    }

    /// Runs a task of the `members` through the gate, withdrawable, and returns its sealed
    /// body. `finished` hears each acceptance command end, with the ledger and the run's id.
    fn run(
        &self,
        members: &str,
        finished: impl Fn(usize, &Ledger, &Path, &str),
    ) -> Result<Value, SimError> {
        let settings = open_settings(&self.state)?;
        let made = origin(&settings, &self.root, 2, Shape::Git)?;
        let hang = self.outside.join("hang.gitconfig");
        if hang.try_exists()? {
            // Git reads its settings from HOME, the state directory, once the origin is made.
            std::fs::copy(&hang, self.state.join(".gitconfig"))?;
        }
        let prepared = prepare(&settings)?;
        let text = format!(
            r#"{{"repo":"{}","base":"HEAD",{members}}}"#,
            made.dir.display()
        );
        let task = Task::parse(text.as_bytes()).map_err(ExecError::Task)?;
        let task_id = identity::run_id(&task, &prepared.tenant, |_| Ok(false))?;
        let limits = settings.ceilings.limits(&task, settings.timeout)?;
        let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
        let ran = |done: usize, _: usize| {
            finished(done, &prepared.ledger, settings.state_dir(), &task_id);
        };
        let asks = Cell::new(0_usize);
        let cancelled = || {
            asks.set(asks.get().saturating_add(1));
            self.cancel_after.is_some_and(|after| asks.get() > after)
        };
        let run = TaskRun {
            task: &task,
            repository: &made.dir,
            settings: &settings,
            task_id: &task_id,
            limits,
            prepared: &prepared,
            watch: Watch {
                ran: &ran,
                cancelled: &cancelled,
            },
        };
        let gate = Gate {
            record: None,
            settings: &settings,
            task_id: &task_id,
            task_digest: "digest",
            tenant: prepared.tenant,
            seal: prepared.seal(),
            clock: crate::runtime::live_clock().map_err(ExecError::Gate)?,
            withdrawal: Some(Withdrawal {
                ledger: &prepared.ledger,
                state: settings.state_dir(),
                tenant: &prepared.tenant_text,
                task_id: &task_id,
                repo: &made.dir,
            }),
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
        Ok(report.json().clone())
    }
}

/// How many results `body` keeps, and its denial lines.
fn kept(body: &Value) -> Result<(usize, Vec<&str>), SimError> {
    let results = body
        .get("results")
        .and_then(Value::as_array)
        .ok_or(SimError::Missing("results"))?;
    let denied = body
        .get("denied")
        .and_then(Value::as_array)
        .ok_or(SimError::Missing("denied"))?;
    Ok((
        results.len(),
        denied.iter().filter_map(Value::as_str).collect(),
    ))
}

/// A withdrawal after any command of three, the last included, keeps what ran, runs no more and
/// rejects the receipt; another tenant's ask changes nothing.
#[test]
fn sim_a_withdrawal_stops_the_run_at_each_boundary() -> TestResult {
    let members = r#""acceptance":[["true"],["true"],["true"]]"#;
    for after in 1..=3_usize {
        for foreign in [false, true] {
            let world = World::new()?;
            let body = world.run(members, |done, ledger, state, id| {
                if done != after {
                    return;
                }
                let marked = own(ledger, state).and_then(|tenant| {
                    let asker = if foreign { "neighbour" } else { &tenant };
                    ledger.withdraw_run(state, asker, id)
                });
                assert!(
                    matches!(marked, Ok(marked) if marked != foreign),
                    "{after} {foreign}: {marked:?}"
                );
            })?;
            let wanted = if foreign {
                (3, Vec::new())
            } else {
                (after, vec![WITHDRAWN])
            };
            assert_eq!(kept(&body)?, wanted, "{after} {foreign}: {body}");
        }
    }
    Ok(())
}

/// Runs `members`, whose blocking command reads `world`'s fifo, and withdraws the run once that
/// command has opened it.
fn withdraw_mid_command(world: &World, members: &str) -> Result<Value, SimError> {
    let fifo: PathBuf = world.outside.join("hold");
    let state: PathBuf = world.state.to_path_buf();
    // The asker hands back its end of the fifo with its answer, so the end is held until read.
    let (answer, answered) = mpsc::sync_channel(1);
    std::thread::scope(|scope| {
        let (path, store) = (fifo.clone(), state.clone());
        // The open returns once the command reads.
        scope.spawn(move || answer.send(ask_once_read(&path, &store)));
        let body = world.run(members, |_, _, _, _| {});
        // A command that never read the fifo leaves the asker waiting: this reader ends it.
        let _released = File::options().read(true).write(true).open(&fifo)?;
        let asked = answered.recv().map_err(io::Error::other)?;
        let body = body?;
        assert!(asked?.1, "the live run was withdrawn: {body}");
        Ok(body)
    })
}

/// Waits for a command to read `fifo`, then withdraws the one run listed under `state`.
fn ask_once_read(fifo: &Path, state: &Path) -> Result<(File, bool), SimError> {
    let writer = File::options().write(true).open(fifo)?;
    let ledger = Ledger::open(state)?;
    let tenant = own(&ledger, state)?;
    let listed = ledger.live_runs(state, &tenant)?;
    let id = listed.first().ok_or(SimError::Missing("a run"))?;
    let marked = ledger.withdraw_run(state, &tenant, &id.0)?;
    Ok((writer, marked))
}

/// A withdrawal while a command or a proof journey runs ends it, keeps what it did and starts
/// no later one.
#[test]
fn sim_a_withdrawal_ends_the_running_command_and_starts_no_other() -> TestResult {
    for journeys in [false, true] {
        let world = World::new()?;
        let fifo = world.outside.join("hold");
        assert!(Command::new("mkfifo").arg(&fifo).status()?.success());
        let marker = world.outside.join("later");
        let blocked = format!(r#"["sh","-c","cat < {}"]"#, fifo.display());
        let later = format!(r#"["touch","{}"]"#, marker.display());
        let members = if journeys {
            format!(r#""acceptance":[["true"]],"proof":{{"journeys":[{blocked},{later}]}}"#)
        } else {
            format!(r#""acceptance":[{blocked},{later}]"#)
        };
        let body = withdraw_mid_command(&world, &members)?;
        assert_eq!(kept(&body)?, (1, vec![WITHDRAWN]), "{journeys}: {body}");
        let interrupted = body
            .get("results")
            .and_then(|results| results.get(0))
            .and_then(|first| first.get("interrupted"))
            .and_then(Value::as_bool);
        assert_eq!(interrupted, Some(!journeys), "{body}");
        assert!(body.get("proof").is_none(), "{body}");
        assert!(!marker.try_exists()?, "no later command ran: {body}");
    }
    Ok(())
}

/// Story: a repository's filter hangs while the task is cloned. A withdrawal, the task's deadline
/// and the owner's cancel each end the run there: the withdrawal seals the rejected report every
/// other one gets, the others are their typed error, and nothing of the clone is left (larry#963).
#[test]
fn sim_a_hung_clone_ends_at_a_withdrawal_a_deadline_and_a_cancel() -> TestResult {
    let members = r#""acceptance":[["true"]]"#;
    let world = World::new()?;
    let fifo = world.outside.join("hold");
    assert!(Command::new("mkfifo").arg(&fifo).status()?.success());
    world.filtered(&format!("cat < {}", fifo.display()))?;
    let body = withdraw_mid_command(&world, members)?;
    assert_eq!(kept(&body)?, (0, vec![WITHDRAWN]), "{body}");
    nothing_left(&world)?;

    for cancelled in [false, true] {
        let mut world = World::new()?;
        world.filtered("sleep 60")?;
        // One ask as the run starts and one before git: the third is of a git that runs.
        world.cancel_after = cancelled.then_some(2);
        let bounded = format!(r#"{members},"deadline_ms":400"#);
        let ended = world.run(if cancelled { members } else { &bounded }, |_, _, _, _| {});
        let typed = match ended {
            Err(SimError::Exec(ExecError::Cancelled)) => cancelled,
            Err(SimError::Exec(ExecError::DeadlinePassed { deadline_ms: 400 })) => !cancelled,
            Ok(_) | Err(_) => false,
        };
        assert!(typed, "cancelled {cancelled}: {ended:?}");
        nothing_left(&world)?;
    }
    Ok(())
}

/// The run of `world` left no workspace, no recorded group and no running task.
fn nothing_left(world: &World) -> TestResult {
    let ledger = Ledger::open(&world.state)?;
    assert!(ledger.live_tasks()?.is_empty(), "a group is still recorded");
    let tenant = own(&ledger, &world.state)?;
    assert!(
        ledger.live_runs(&world.state, &tenant)?.is_empty(),
        "a run is still live"
    );
    let left = std::fs::read_dir(world.state.join("ws"))?.count();
    assert_eq!(left, 0, "a workspace is left");
    Ok(())
}

/// A store that cannot say whether the run was withdrawn ends the command, and its fault is the
/// answer.
#[test]
fn sim_an_unanswering_store_ends_the_command() -> TestResult {
    let state = scratch("withdraw-broken")?;
    let ledger = Ledger::open(&state)?;
    let limits = ledger.command_limits("ada")?;
    ledger.conn.execute("DROP TABLE running_tasks", [])?;
    let settings = settings(&state, None)?;
    let argv = [String::from("sleep"), String::from("30")];
    let ran = run_command(
        &argv,
        Place::Open(&state),
        &path_env()?,
        settings.timeout,
        &ledger,
        "run",
        RunHooks::new(&|| false, None, limits, "ada"),
    );
    assert!(
        matches!(ran, Err(ExecError::Sql(_))),
        "{:?}",
        ran.map(|result| result.passed())
    );
    assert!(ledger.live_tasks()?.is_empty(), "its group is settled");
    Ok(())
}
