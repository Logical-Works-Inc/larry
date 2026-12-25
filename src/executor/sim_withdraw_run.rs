//! The half of the withdrawal simulations that runs a task: its clone, its commands and what each
//! leaves when a withdrawal ends it (larry#772, larry#963).

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;

use lgwks_std::json::Value;

use super::super::{Ledger, WITHDRAWN, Withdrawal};
use super::TestResult;
use crate::executor::body::{TaskRun, finish_task, prepare_task};
use crate::executor::gate::{Gate, Subject, admit_then, required_scopes};
use crate::executor::prepared::prepare;
use crate::executor::sim_tree::{Scratch, Shape, origin, path_env, scratch, settings};
use crate::executor::{
    ExecError, Place, Platform, RunHooks, Settings, Task, Watch, identity, run_command,
};
use crate::sim_error::SimError;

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
