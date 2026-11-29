//! The task body the admission gate runs: the clone, the model step, the acceptance commands,
//! the proof the repo's floor is judged on, and the one seal (larry#439, larry#701, larry#711).

use std::path::Path;

use lgwks_std::json::Value;

use super::proof_run::Runner;
use super::seal::{SealedRun, seal_run};
use super::workspace::Workspace;
use super::{ExecError, Place, Prepared, Report, RunHooks, Settings, Task, Watch};
use super::{author, ceiling, confine, digest_hex, island, run_command};

/// Runs `task` over `repository`: clones it at the base, has
/// the model write the brief's files when the task carries one, runs each
/// acceptance command in order, then the proof commands, and returns the report with the
/// staged diff, sealed under the tenant's key. It runs at most once, inside the
/// gate's bound owner reach. A deadline spent before the clone refuses typed;
/// after it seals a rejected report keeping every result, the cut command's
/// with `timed_out: true`, and the spent deadline beside the results (larry#439).
/// A run its `watch` cancels is [`ExecError::Cancelled`] with nothing sealed (larry#506).
pub(super) fn run_task(
    task: &Task,
    repository: &Path,
    settings: &Settings,
    task_id: &str,
    limits: ceiling::Limits,
    prepared: &Prepared,
    watch: Watch<'_>,
) -> Result<Report, ExecError> {
    let ledger = &prepared.ledger;
    let tenant_text = prepared.tenant_text.as_str();
    let tenant_seal = prepared.seal();
    // The digest names the same bytes admission checked, recomputed where the report seals them.
    let task_digest = digest_hex(task.bytes());
    // The one clock the deadline reads, anchored like every executor clock (larry#268).
    let clock = larry_runtime::live_clock().map_err(ExecError::Gate)?;
    let deadline = ceiling::Deadline::start(&clock, limits);
    // Every command runs confined, because it runs the repository's own code (larry#498). Only
    // the operator's opt-out opens a task, and never one with a brief or from the MCP door,
    // where the model or a remote peer chose what runs (larry#324, ADR 0088). A confined
    // command reaches the network only when the task asks and the policy grants it.
    let confined = !settings.open || task.refuses_opt_out();
    let network = !confined || task.network();
    // A host that cannot confine refuses the task here, before the route, the clone or a
    // command, with the typed refusal a terminal session already uses (larry#243).
    if confined {
        confine::supported(confine::Platform::host()).map_err(ExecError::Confine)?;
    }
    // The repo's floor is read before anything runs: a store that cannot answer runs nothing.
    let floor = match ledger.proof_floor(tenant_text, repository)? {
        Some(floor) => floor.to_json(),
        None => Value::Null,
    };
    let step = author::model_step(task, settings, ledger, task_id)?;
    deadline.cap(limits.timeout)?;
    let workspace = clone(task, repository, settings, task_id)?;
    // The tenant's digest, the same text a route row is keyed by, names the
    // cache partition so no two tenants share a prompt prefix (larry#230).
    let partition = digest_hex(tenant_text.as_bytes());
    let redactor = settings.redactor(ledger)?;
    let mut runner = Runner {
        task,
        settings,
        ledger,
        task_id,
        deadline: &deadline,
        limit: limits.timeout,
        command_limits: prepared.limits,
        spent: false,
        watch,
    };
    let plan = task.proof_plan();
    // The "before" numbers are measured on their own clone of the base, nested under this
    // run's workspace, so nothing they leave enters the change.
    let before = if plan.numbers.is_empty() {
        Vec::new()
    } else {
        let base = clone(task, repository, settings, &format!("{task_id}/before"))?;
        let confine = confinement(settings, &base, confined, network)?;
        runner.measure(&plan.numbers, place(confine.as_ref(), base.path()))?
    };
    // A clone in progress finishes first; a cancel then stops the run before the model.
    watch.check()?;
    let authored = step
        .map(|step| step.write(workspace.path(), &partition, &redactor, watch))
        .transpose()?;
    let confine = confinement(settings, &workspace, confined, network)?;
    let mut results = Vec::with_capacity(task.acceptance().len());
    for argv in task.acceptance() {
        // A command ends at its timeout, at the task's deadline, or when the run's owner
        // cancels (larry#242, larry#439, larry#506).
        watch.check()?;
        // A deadline spent before the next command starts seals what the run leaves: nothing
        // later starts, and the report keeps every result so far.
        let (timeout, capped) = match deadline.cap(limits.timeout) {
            Ok(next) => next,
            Err(ExecError::DeadlinePassed { .. }) => {
                runner.spent = true;
                break;
            }
            Err(other) => return Err(other),
        };
        let result = run_command(
            &task.argv_for(argv),
            place(confine.as_ref(), workspace.path()),
            &settings.path,
            timeout,
            ledger,
            task_id,
            RunHooks::new(watch.cancelled, None, prepared.limits),
        )?;
        // A cancelled command's group is already reaped; a run cut short is never sealed.
        if result.interrupted() {
            return Err(ExecError::Cancelled);
        }
        // The group the deadline killed is already reaped: its result stays, the task ends
        // sealed, and no later command starts.
        let cut = deadline.after(capped, result.timed_out()).is_err();
        results.push(result.into_json());
        (watch.ran)(results.len(), task.acceptance().len());
        if cut {
            runner.spent = true;
            break;
        }
    }
    // The change is what the brief and the acceptance commands left; the proof commands run
    // after it is taken, so what they write is not part of it.
    let diff = workspace.diff(task.base())?;
    let proof = runner.after(
        plan,
        &floor,
        &before,
        place(confine.as_ref(), workspace.path()),
        workspace.path(),
    )?;
    Ok(seal_run(
        SealedRun {
            task_id,
            task_digest: &task_digest,
            results,
            authored,
            diff,
            proof,
            deadline_ms: runner.spent.then_some(limits.deadline_ms),
            confined,
            network,
        },
        tenant_seal.id,
        tenant_seal.key,
    ))
}

/// A clone of `repository` at the task's base in the workspace `name`, its faults reported
/// where this state directory's are.
fn clone(
    task: &Task,
    repository: &Path,
    settings: &Settings,
    name: &str,
) -> Result<Workspace, ExecError> {
    let mut workspace = Workspace::create(
        &settings.state_dir,
        repository,
        task.base(),
        name,
        &settings.path,
    )?;
    workspace.faults = settings.faults().clone();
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
        .then(|| island::confine_over(confine::Platform::host(), settings, workspace, network))
        .transpose()
}

/// Where a command of this run goes: confined when the run is, else open in `tree`.
fn place<'run>(confine: Option<&'run confine::Confine>, tree: &'run Path) -> Place<'run> {
    match confine {
        Some(confine) => Place::Confined(confine),
        None => Place::Open(tree),
    }
}
