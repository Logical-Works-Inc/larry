//! What the admission gate runs for one task, effect by effect (larry#768): the clones and the
//! reading of a brief's files are the task's own effect; each "before" measure, each model call
//! of the brief (larry#769), each acceptance command and each journey, "after" measure and
//! mutation run (larry#770) is its own; then the one seal, which judges the repo's floor over
//! the proof (larry#439, larry#701, larry#711).

use std::path::Path;
use std::rc::Rc;

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::json::{self, Value, json};

use super::command::{Backoff, Stop};
use super::fence_control::Slot;
use super::gate::steps::{Commands, Reach, Spec};
use super::ledger::runs::WITHDRAWN;
use super::proof_run::{self, Runner};
use super::seal::{SealedRun, seal_run};
use super::workspace::Workspace;
use super::{ExecError, Place, Prepared, Report, RunHooks, Settings, Task, Watch};
use super::{Platform, author, ceiling, confine, digest_hex, island, run_command};
use crate::contracts::authority::Scope;
use crate::runtime::error::RuntimeError;

/// What every effect of one task runs with.
#[derive(Clone, Copy)]
pub(super) struct TaskRun<'env> {
    /// The task.
    pub(super) task: &'env Task,
    /// The repository it clones.
    pub(super) repository: &'env Path,
    /// The executor's settings.
    pub(super) settings: &'env Settings,
    /// The run's id.
    pub(super) task_id: &'env str,
    /// The ceilings it runs under.
    pub(super) limits: ceiling::Limits,
    /// The opened ledger, tenant and seal key.
    pub(super) prepared: &'env Prepared,
    /// The run's owner.
    pub(super) watch: Watch<'env>,
}

impl<'env> TaskRun<'env> {
    /// A runner of proof and measure commands under `deadline`.
    fn runner<'run>(self, deadline: &'run ceiling::Deadline<'run>, spent: bool) -> Runner<'run>
    where
        'env: 'run,
    {
        Runner {
            task: self.task,
            settings: self.settings,
            ledger: &self.prepared.ledger,
            task_id: self.task_id,
            tenant: &self.prepared.tenant_text,
            deadline,
            limit: self.limits.timeout,
            command_limits: self.prepared.limits,
            spent,
            watch: self.watch,
        }
    }
}

/// A clone commands run in, with their confinement, held by each effect's work until it is run
/// or dropped unrun.
#[derive(Clone)]
struct Tree {
    /// The clone.
    workspace: Rc<Workspace>,
    /// The confinement of its commands, `None` when the operator opened the task.
    confine: Rc<Option<confine::Confine>>,
}

impl Tree {
    /// `workspace` with the confinement its commands run under.
    fn new(workspace: Workspace, confine: Option<confine::Confine>) -> Tree {
        Tree {
            workspace: Rc::new(workspace),
            confine: Rc::new(confine),
        }
    }
}

/// What the task's own effect leaves for the effects after it.
pub(super) struct Stage<'env> {
    /// The whole-task deadline, started before the clone.
    deadline: ceiling::Deadline<'env>,
    /// The clone the "before" numbers are measured on, when the task names a number. It is
    /// nested under the change's clone, so it is declared, and so dropped, before it.
    base: Option<Tree>,
    /// The clone of the change, which every other command runs in.
    tree: Tree,
    /// The brief read and ready for its model calls, when the task carries one.
    brief: Option<author::Authoring<'env>>,
    /// The repo's proof floor as the proof seals it, `null` when no root has one.
    floor: Value,
    /// Whether the commands run confined.
    confined: bool,
    /// Whether they reach the network.
    network: bool,
}

/// Clones `run.repository` at the task's base, once more for the "before" numbers, and reads the
/// brief's files when the task carries one; no model call is sent and no command is run here. A
/// deadline spent before the clone refuses typed. It runs at most once, inside the owner's bound
/// reach of the task's own effect.
pub(super) fn prepare_task<'env>(
    platform: Platform,
    run: TaskRun<'env>,
    clock: &'env Clock,
) -> Result<Stage<'env>, ExecError> {
    let TaskRun {
        task,
        repository,
        settings,
        task_id,
        limits,
        prepared,
        watch,
    } = run;
    let ledger = &prepared.ledger;
    let deadline = ceiling::Deadline::start(clock, limits);
    // Every command runs confined, because it runs the repository's own code (larry#498). Only
    // the operator's opt-out opens a task, and never one with a brief or from the MCP door,
    // where the model or a remote peer chose what runs (larry#324, ADR 0088). A confined
    // command reaches the network only when the task asks and the policy grants it.
    let confined = !settings.open || task.refuses_opt_out();
    let network = !confined || task.network();
    // A host that cannot confine refuses the task here, before the route, the clone or a
    // command, with the typed refusal a terminal session already uses (larry#243).
    // Windows has no open task either: `opted_out` refuses the setting, and this refuses the task
    // whatever the settings say (larry#962).
    if confined || platform == Platform::Windows {
        confine::supported(platform).map_err(ExecError::Confine)?;
    }
    // The repo's floor is read before anything runs: a store that cannot answer runs nothing.
    let floor = match ledger.proof_floor(&prepared.tenant_text, repository)? {
        Some(floor) => floor.to_json(),
        None => Value::Null,
    };
    let step = author::model_step(task, settings, ledger, task_id)?;
    deadline.cap(limits.timeout)?;
    // Git is asked for as a command is: the owner's cancel and the deadline at every slice, a
    // withdrawal from outside at gaps that double (larry#963).
    let asks = Backoff::default();
    let stop = || {
        watch.check()?;
        deadline.check()?;
        if asks.due() && ledger.run_withdrawn(&prepared.tenant_text, task_id)? {
            return Err(ExecError::Withdrawn);
        }
        Ok(())
    };
    let workspace = clone(run, task_id, &stop)?;
    // The tenant's digest, the same text a route row is keyed by, names the
    // cache partition so no two tenants share a prompt prefix (larry#230).
    let partition = digest_hex(prepared.tenant_text.as_bytes());
    let redactor = settings.redactor(ledger)?;
    // The "before" numbers are measured on their own clone of the base, nested under this
    // run's workspace, so nothing they leave enters the change.
    let base = if task.proof_plan().numbers.is_empty() {
        None
    } else {
        let base = clone(run, &format!("{task_id}/before"), &stop)?;
        let confine = confinement(settings, &base, confined, network)?;
        Some(Tree::new(base, confine))
    };
    // Whatever ends a clone in progress (larry#963), a cancel that lands just after it stops the
    // run here, before the model.
    watch.check()?;
    let brief = step
        .map(|step| step.read(workspace.path(), &partition, &redactor))
        .transpose()?;
    let confine = confinement(settings, &workspace, confined, network)?;
    Ok(Stage {
        deadline,
        base,
        tree: Tree::new(workspace, confine),
        brief,
        floor,
        confined,
        network,
    })
}

/// Runs the "before" measures, sends each model call of the brief, runs each acceptance command,
/// then each proof command, every one its own effect, and returns the report with the staged
/// diff, sealed under the tenant's key. The first effect the gate refuses ends the run: no later
/// request leaves or command starts, and the report names the refusal and is rejected. A deadline
/// spent seals a rejected report keeping every result, the cut command's with `timed_out: true`,
/// and the spent deadline beside the results (larry#439). A run its `watch` cancels is
/// [`ExecError::Cancelled`] with nothing sealed (larry#506).
pub(super) fn finish_task<'env>(
    run: TaskRun<'env>,
    stage: Stage<'env>,
    commands: &mut Commands<'env, '_>,
) -> Result<Report, ExecError> {
    let TaskRun {
        task,
        task_id,
        limits,
        prepared,
        ..
    } = run;
    let Stage {
        deadline,
        base,
        tree,
        brief,
        floor,
        confined,
        network,
    } = stage;
    let effects = Effects {
        run,
        deadline,
        tree,
        // The digest names the same bytes admission checked, recomputed where the report
        // seals them.
        task_digest: digest_hex(task.bytes()),
    };
    let mut ran = Ran {
        results: Vec::with_capacity(task.acceptance().len()),
        denied: None,
        spent: false,
    };
    let before = effects.before(commands, base, &mut ran)?;
    let authored = brief
        .map(|brief| effects.author(commands, brief, &mut ran))
        .transpose()?;
    effects.acceptance(commands, &mut ran)?;
    // The change is what the brief and the acceptance commands left; the proof commands run
    // after it is taken, so what they write is not part of it.
    let diff = effects.tree.workspace.diff(task.base())?;
    // A run the gate stopped seals no proof.
    let mut proof = None;
    if ran.denied.is_none() {
        proof = effects.prove(commands, &floor, &before, &mut ran)?;
    }
    // The last word on a withdrawal (larry#772): one accepted before this rejects the run,
    // whichever effect it landed in, and one asked after it finds no running task.
    if let Some(row) = commands.withdrawal
        && row.end()?
    {
        ran.denied = Some(String::from(WITHDRAWN));
        proof = None;
    }
    let tenant_seal = prepared.seal();
    Ok(seal_run(
        SealedRun {
            task_id,
            task_digest: &effects.task_digest,
            results: ran.results,
            denied: ran.denied,
            authored,
            diff,
            proof,
            deadline_ms: ran.spent.then_some(limits.deadline_ms),
            confined,
            network,
        },
        tenant_seal.id,
        tenant_seal.key,
    ))
}

/// What the effects after the task's own share.
struct Effects<'env> {
    /// What every effect runs with.
    run: TaskRun<'env>,
    /// The whole-task deadline.
    deadline: ceiling::Deadline<'env>,
    /// The clone of the change.
    tree: Tree,
    /// The task document's digest, which every later effect binds to.
    task_digest: String,
}

/// What the effects after the task's own came to.
struct Ran {
    /// Every result the run kept.
    results: Vec<Value>,
    /// The refusal that stopped the run, when the gate refused an effect.
    denied: Option<String>,
    /// Whether the deadline is spent.
    spent: bool,
}

/// One command of a proof plan: the name its effect is told by, where the host's fence action
/// finds it, and its argv.
struct Proving<'plan> {
    /// What follows `<task>/proof/` in its effect's id.
    name: String,
    /// Where it stands among the run's effects.
    slot: Slot,
    /// The argv the task document names.
    argv: &'plan [String],
}

impl<'env> Effects<'env> {
    /// Measures each "before" number on `base`, each its own effect, and returns what each
    /// printed. The clone goes when this returns, before the model or a command runs.
    fn before(
        &self,
        commands: &mut Commands<'env, '_>,
        base: Option<Tree>,
        ran: &mut Ran,
    ) -> Result<Vec<Option<String>>, ExecError> {
        let Some(base) = base else {
            return Ok(Vec::new());
        };
        let task = self.run.task;
        let mut measured = Vec::new();
        for (at, number) in task.proof_plan().numbers.iter().enumerate() {
            let proving = Proving {
                name: format!("before/{at}"),
                slot: Slot::Before(at),
                argv: &number.command,
            };
            let result =
                self.proving(commands, ran, &base, &proving, move |runner, place, _| {
                    runner.run(&number.command, place)
                })?;
            measured.push(result.as_ref().and_then(proof_run::number_of));
        }
        Ok(measured)
    }

    /// Sends each model call of the brief in order, each its own effect bound to the bytes it
    /// sends, until one is refused, and returns the record of every file written.
    fn author(
        &self,
        commands: &mut Commands<'env, '_>,
        brief: author::Authoring<'env>,
        ran: &mut Ran,
    ) -> Result<Vec<Value>, ExecError> {
        let (task_id, watch) = (self.run.task_id, self.run.watch);
        let brief = Rc::new(brief);
        let mut records = Vec::new();
        for call in brief.calls() {
            if ran.denied.is_some() {
                break;
            }
            watch.check()?;
            let named = json!({
                "task": self.task_digest,
                "call": call.at(),
                "request": digest_hex(call.body()),
            });
            let spec = Spec::model(task_id, call.at(), binding(&named)?);
            let held = Rc::clone(&brief);
            match commands.effect(spec, move || held.write(&call, watch))? {
                Reach::Ran(record) => records.push(record),
                Reach::Refused(line) => ran.denied = Some(line),
            }
        }
        Ok(records)
    }

    /// Runs each acceptance command in order, each its own effect, until one is refused or the
    /// deadline is spent.
    fn acceptance(
        &self,
        commands: &mut Commands<'env, '_>,
        ran: &mut Ran,
    ) -> Result<(), ExecError> {
        let TaskRun {
            task,
            settings,
            task_id,
            limits,
            prepared,
            watch,
            ..
        } = self.run;
        let total = task.acceptance().len();
        for (ordinal, argv) in task.acceptance().iter().enumerate() {
            if ran.denied.is_some() {
                break;
            }
            // A command ends at its timeout, at the task's deadline, or when the run's owner
            // cancels (larry#242, larry#439, larry#506).
            watch.check()?;
            // A deadline spent before the next command starts seals what the run leaves:
            // nothing later starts, and the report keeps every result so far.
            let (timeout, capped) = match self.deadline.cap(limits.timeout) {
                Ok(next) => next,
                Err(ExecError::DeadlinePassed { .. }) => {
                    ran.spent = true;
                    break;
                }
                Err(other) => return Err(other),
            };
            let argv = task.argv_for(argv);
            let named = json!({"task": self.task_digest, "command": ordinal, "argv": argv});
            let spec = Spec::command(task_id, ordinal, command_scopes(task), binding(&named)?);
            let tree = self.tree.clone();
            let reach = commands.effect(spec, move || {
                let result = run_command(
                    &argv,
                    place((*tree.confine).as_ref(), tree.workspace.path()),
                    &settings.path,
                    timeout,
                    &prepared.ledger,
                    task_id,
                    RunHooks::new(
                        watch.cancelled,
                        None,
                        prepared.limits,
                        &prepared.tenant_text,
                    ),
                )?;
                // A cancelled command's group is already reaped; a run cut short is never
                // sealed. One a person withdrew keeps its result and seals rejected (larry#772).
                if result.interrupted() && (watch.cancelled)() {
                    return Err(ExecError::Cancelled);
                }
                Ok(result)
            })?;
            let result = match reach {
                Reach::Ran(result) => result,
                Reach::Refused(line) => {
                    ran.denied = Some(line);
                    break;
                }
            };
            // The group the deadline killed is already reaped: its result stays, the task
            // ends sealed, and no later command starts.
            let cut = self.deadline.after(capped, result.timed_out()).is_err();
            ran.results.push(result.into_json());
            (watch.ran)(ran.results.len(), total);
            if cut {
                ran.spent = true;
                break;
            }
        }
        Ok(())
    }

    /// The report's proof member beside the repo's `floor`: each journey, each "after" measure
    /// and the mutation run as its own effect, or `None` when the gate refused one. A plan that
    /// starts no command records its claims.
    fn prove(
        &self,
        commands: &mut Commands<'env, '_>,
        floor: &Value,
        before: &[Option<String>],
        ran: &mut Ran,
    ) -> Result<Option<Value>, ExecError> {
        let task = self.run.task;
        let plan = task.proof_plan();
        // These commands are counted on from the acceptance commands, in the order they run.
        let mut place = task.acceptance().len();
        let mut next = move || {
            let slot = Slot::Command(place);
            place = place.saturating_add(1);
            slot
        };
        let mut journeys = Vec::with_capacity(plan.journeys.len());
        for (at, journey) in plan.journeys.iter().enumerate() {
            let proving = Proving {
                name: format!("journey/{at}"),
                slot: next(),
                argv: journey,
            };
            let result = self.proving(
                commands,
                ran,
                &self.tree,
                &proving,
                move |runner, place, _| runner.run(journey, place),
            )?;
            journeys.extend(result);
        }
        let mut after = Vec::with_capacity(plan.numbers.len());
        for (at, number) in plan.numbers.iter().enumerate() {
            let proving = Proving {
                name: format!("after/{at}"),
                slot: next(),
                argv: &number.command,
            };
            let result = self.proving(
                commands,
                ran,
                &self.tree,
                &proving,
                move |runner, place, _| runner.run(&number.command, place),
            )?;
            after.push(result.as_ref().and_then(proof_run::number_of));
        }
        let mutants = match plan.mutants {
            Some(ref mutation) => {
                let proving = Proving {
                    name: String::from("mutants"),
                    slot: next(),
                    argv: &mutation.command,
                };
                self.proving(
                    commands,
                    ran,
                    &self.tree,
                    &proving,
                    move |runner, place, root| runner.mutate(mutation, place, root),
                )?
            }
            None => Value::Null,
        };
        Ok(ran
            .denied
            .is_none()
            .then(|| proof_run::member(plan, floor, before, &journeys, &after, &mutants)))
    }

    /// Drives the proof command `proving` over `tree` as its own effect. Once the deadline is
    /// spent `work` starts nothing, so it is no effect; once the gate has refused an effect it is
    /// not run at all.
    fn proving<R: Default + 'env>(
        &self,
        commands: &mut Commands<'env, '_>,
        ran: &mut Ran,
        tree: &Tree,
        proving: &Proving<'_>,
        work: impl FnOnce(&mut Runner<'_>, Place<'_>, &Path) -> Result<R, ExecError> + 'env,
    ) -> Result<R, ExecError> {
        if ran.denied.is_some() {
            return Ok(R::default());
        }
        let (run, deadline, spent) = (self.run, self.deadline, ran.spent);
        run.watch.check()?;
        let argv = run.task.argv_for(proving.argv);
        let named = json!({"task": self.task_digest, "proof": proving.name, "argv": argv});
        let tree = tree.clone();
        let work = move || {
            let mut runner = run.runner(&deadline, spent);
            let root = tree.workspace.path();
            let value = work(&mut runner, place((*tree.confine).as_ref(), root), root)?;
            Ok((value, runner.spent))
        };
        let reach = if spent {
            Reach::Ran(work()?)
        } else {
            let spec = Spec::proof(
                run.task_id,
                &proving.name,
                proving.slot,
                command_scopes(run.task),
                binding(&named)?,
            );
            commands.effect(spec, work)?
        };
        match reach {
            Reach::Ran((value, spent)) => {
                ran.spent = spent;
                Ok(value)
            }
            Reach::Refused(line) => {
                ran.denied = Some(line);
                Ok(R::default())
            }
        }
    }
}

/// The scopes one command needs: it spawns a process, and reaches the network only when the
/// task asks for it.
fn command_scopes(task: &Task) -> std::collections::BTreeSet<Scope> {
    let mut scopes = std::collections::BTreeSet::from([Scope::ProcessSpawn]);
    if task.network() {
        scopes.insert(Scope::NetworkEgress);
    }
    scopes
}

/// The bytes one effect's payload binds to.
fn binding(named: &Value) -> Result<Vec<u8>, ExecError> {
    json::to_vec(named).map_err(|error| ExecError::Gate(RuntimeError::from(error)))
}

/// A clone of the task's repository at its base in the workspace `name`, its faults reported
/// where this state directory's are. `stop` is asked while git runs.
fn clone(run: TaskRun<'_>, name: &str, stop: Stop<'_>) -> Result<Workspace, ExecError> {
    let mut workspace = Workspace::create(
        &run.settings.state_dir,
        run.repository,
        run.task.base(),
        name,
        &run.settings.path,
        stop,
    )?;
    workspace.faults = run.settings.faults().clone();
    Ok(workspace)
}

/// The confinement of `workspace`'s commands when the task is `confined`, with sockets open
/// only when `network` says so.
fn confinement(
    settings: &Settings,
    workspace: &Workspace,
    confined: bool,
    network: bool,
) -> Result<Option<confine::Confine>, ExecError> {
    confined
        .then(|| island::confine_over(Platform::host(), settings, workspace, network))
        .transpose()
}

/// Where a command of this run goes: confined when the run is, else open in `tree`.
fn place<'run>(confine: Option<&'run confine::Confine>, tree: &'run Path) -> Place<'run> {
    match confine {
        Some(confine) => Place::Confined(confine),
        None => Place::Open(tree),
    }
}
