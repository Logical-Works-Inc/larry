//! The admission gate (larry#164): a run's effects happen only inside the
//! runtime's owner call, after the gate authorized each (larry#768).
//!
//! Source: OWASP ASVS 4.0.3 chapter V4 (access control) — §4.1.1 rejects a
//! request whose privilege level is insufficient at the server, §4.1.3 denies
//! by default, and §4.2.1 puts the enforcement at the action's boundary rather
//! than the entry point; plus larry#164. The executor is the server here:
//! `LARRY_POLICY` is the operator's policy, each task declares the scopes it
//! needs (repository read and process spawn always; file write and model
//! invoke when it carries a brief), and `larry-runtime` gates the declared
//! work before each effect is dispatched exactly once inside the bound owner
//! reach (`steps`). A denial runs nothing past the effect it names, and the
//! sealed report says so.
//!
//! Each task's runtime journal is durable (larry#75, ADR 0023): the file
//! `journals/<task>.journal` under the state directory takes every entry
//! before the runtime does, and goes once the task returns. A file a killed
//! executor left is recovered by `executor::recovery` at a host's first start,
//! or by the keyed retry of that run on a host already started (larry#500),
//! and the retry is answered from that evidence instead of running the body
//! again (larry#182 defect 3).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use crate::contracts::authority::{BudgetUnit, Scope};
use crate::contracts::ids::TenantId;
use crate::contracts::replay::{CapabilitySnapshot, PolicySnapshot, ValiditySnapshot};
use crate::runtime::error::RuntimeError;
use crate::runtime::projection::FoldProjection;
use crate::runtime::protocol::PrincipalIssuer;
use crate::runtime::{RuntimeSettings, restore};
use lgwks_runtime::kernel::clock::Clock;

use super::ExecError;
use super::Ledger;
use super::Platform;
use super::Report;
use super::Settings;
use super::Task;
use super::identity;
use super::ledger::runs::{WITHDRAWN, Withdrawal};
use super::private_tree;
use super::recovery::{JOURNALS_DIR, RunLock, journal_path, recovered_evidence, settle_own};
use crate::faults::{Fault, Faults};

/// The owner boundary: one step of a run as one external effect. `super` admits
/// the run and seals the report; this module is the owner the bound reach calls
/// (larry#545).
#[path = "gate_owner.rs"]
pub(super) mod owner;

/// The effects of one run, each admitted and reached on its own (larry#768).
#[path = "gate_steps.rs"]
pub(super) mod steps;

/// The prefix every policy revision digest carries, so a revision computed here
/// can never collide with a digest computed for another purpose.
const POLICY_REVISION_TAG: &[u8] = b"larry/executor/policy-revision/v1\0";

/// The request each effect costs against its run's budget.
const TASK_COST: u64 = 1;

/// The most effects one run submits: the task's own, one model call for each of
/// the 64 files a brief may name, one for each of the 16 acceptance commands a
/// document may carry, and one for each proof command (8 "before" measures, 16
/// journeys, 8 "after" measures and the mutation run). It is the run's request
/// budget and its fence's offline ceiling.
const MAX_EFFECTS: u32 = 114;

/// The most effects one terminal session submits (larry#771): its setup; one model call for
/// each of 256 steps and up to two refused replies before it, 8 window shrinks and one drop
/// of the tools; each of the 256 steps; and the apply of its change.
pub(super) const MAX_SESSION_EFFECTS: u32 = 1_035;

/// The runs a session's effects take in the run table, one each: its durable journal retires
/// none.
const MAX_SESSION_RUNS: usize = 1_035;

/// The scopes the executor is capable of. The capability snapshot pins them,
/// so the policy alone decides what a task may do.
const EXECUTOR_CAPABILITIES: [Scope; 6] = [
    Scope::FileRead,
    Scope::FileWrite,
    Scope::ProcessSpawn,
    Scope::ModelInvoke,
    Scope::ModelCommand,
    Scope::NetworkEgress,
];

/// The policy when `LARRY_POLICY` is unset: the five scopes a task uses, network
/// egress among them because a model call sends bytes off this host (larry#589). A
/// model command (larry#93) is never in it: only an operator who isolates the commands
/// outside Larry, as a Harbor task container does, names `model.command`. A terminal
/// session that confines its own commands to a workspace copy (larry#243, ADR 0046)
/// needs no such scope and runs under this policy as it is.
const DEFAULT_POLICY: [Scope; 5] = [
    Scope::FileRead,
    Scope::FileWrite,
    Scope::ProcessSpawn,
    Scope::ModelInvoke,
    Scope::NetworkEgress,
];

/// The policy when `LARRY_POLICY` is unset.
fn default_policy() -> BTreeSet<Scope> {
    DEFAULT_POLICY.iter().copied().collect()
}

/// The scopes a terminal session needs (larry#93): everything a briefed task needs,
/// plus the model choosing the commands.
pub(super) fn session_scopes() -> BTreeSet<Scope> {
    EXECUTOR_CAPABILITIES.iter().copied().collect()
}

/// The scopes a terminal session needs when Larry itself confines each command to a
/// workspace copy (larry#243): a briefed task's scopes without `model.command`, which
/// names a command run on the host with no confinement of Larry's own.
pub(super) fn isolated_scopes() -> BTreeSet<Scope> {
    let mut scopes = session_scopes();
    scopes.remove(&Scope::ModelCommand);
    scopes
}

/// The prefix the estate capability names carry and a policy name omits.
const CAPABILITY_PREFIX: &str = "larry.";

/// The tenants one executor state directory serves: its own, because the
/// tenant is derived from the directory (larry#182). Every shared runtime cap
/// is whole to that one tenant, and the shipped path names the count rather
/// than leaving a default nothing reached (larry#333, SD-1).
const SERVED_TENANTS: usize = 1;

/// The runtime settings one task runs under: the revision of the policy record
/// it runs under, the executor's capabilities, one request for each effect, and
/// the runtime's own default lease.
///
/// The revision is derived from the record itself, so the same `LARRY_POLICY`
/// always names the same revision and a changed policy names a different one,
/// rather than a constant only this build knows (larry#212).
pub(super) fn task_settings(policy: &BTreeSet<Scope>) -> RuntimeSettings {
    settings_for(policy, MAX_EFFECTS)
}

/// The settings a terminal session runs under: a task's, with room for each step and model
/// call as its own effect (larry#771). Recovery restores every journal under them, since they
/// hold whatever a task's journal holds too.
pub(super) fn session_settings(policy: &BTreeSet<Scope>) -> RuntimeSettings {
    let mut settings = settings_for(policy, MAX_SESSION_EFFECTS);
    settings.run_capacity = MAX_SESSION_RUNS;
    settings
}

/// The settings of a run that submits at most `effects` effects.
fn settings_for(policy: &BTreeSet<Scope>, effects: u32) -> RuntimeSettings {
    let mut settings = RuntimeSettings::with_defaults(
        PolicySnapshot::new(policy_revision(policy), policy.clone()),
        CapabilitySnapshot::new(EXECUTOR_CAPABILITIES.iter().copied().collect()),
        ValiditySnapshot::new(SystemTime::UNIX_EPOCH),
        BudgetUnit::Requests,
        u64::from(effects),
    );
    settings.max_tenants = SERVED_TENANTS;
    // The operator's policy and fence action are read once, before the run, and
    // nothing the run can reach changes them, so the run's whole named work is
    // its offline exposure (E71): the runtime's default of 64 would refuse the
    // last model calls and every command of a 64-file brief.
    settings.offline_dispatch_bound = effects;
    settings
}

/// The revision of one policy record: a digest over the policy's own scope
/// names, in `Scope` order, so the same admitted set always yields the same
/// revision and a decision is only ever comparable inside one (larry#212).
fn policy_revision(policy: &BTreeSet<Scope>) -> u64 {
    let mut record = String::new();
    for scope in policy {
        record.push_str(&scope_name(*scope));
        record.push('\n');
    }
    let digest =
        crate::contracts::ids::ContentDigest::over(&[POLICY_REVISION_TAG, record.as_bytes()]);
    let mut revision = 0u64;
    for byte in digest.as_bytes().iter().take(8) {
        revision = (revision << 8) | u64::from(*byte);
    }
    revision
}

/// `settings` with its validity pinned to the admission lease that starts at
/// `now`: the lease length is the runtime's own setting, so the executor keeps
/// no clock constant of its own (larry#212).
pub(super) fn with_expiry(
    settings: RuntimeSettings,
    now: SystemTime,
) -> Result<RuntimeSettings, RuntimeError> {
    let mut settings = settings;
    settings.validity = ValiditySnapshot::new(lease_end(now, settings.lease)?);
    Ok(settings)
}

/// The dotted name a scope carries in `LARRY_POLICY` and in a denial line: the
/// estate capability name `replay::capability` gives it (larry#77), without
/// its `larry.` prefix, so the scope-to-name mapping has one owner.
pub(super) fn scope_name(scope: Scope) -> String {
    let capability = crate::contracts::replay::capability(scope);
    let name = capability.as_str();
    match name.strip_prefix(CAPABILITY_PREFIX) {
        Some(short) => short.to_owned(),
        None => name.to_owned(),
    }
}

/// The scope a policy name admits, or `None` for a name that is not one.
fn named_scope(name: &str) -> Option<Scope> {
    EXECUTOR_CAPABILITIES
        .iter()
        .copied()
        .find(|scope| scope_name(*scope) == name)
}

/// The `LARRY_POLICY` scopes `read` yields: unset is the five scopes the
/// executor uses, the empty string is no scope, names are trimmed and
/// comma-separated, and an unknown name is a typed refusal.
pub(super) fn policy(read: &impl Fn(&str) -> Option<String>) -> Result<BTreeSet<Scope>, ExecError> {
    let Some(text) = read("LARRY_POLICY") else {
        return Ok(default_policy());
    };
    policy_names(Some(&text))
}

/// Refuses unless `LARRY_POLICY` lets bytes leave for a model (larry#589): the
/// gate of `larry model`, which runs no task and so passes no admission.
///
/// # Errors
///
/// [`ExecError::ModelRefused`] on Windows, [`ExecError::BadPolicy`] for a name that is no scope,
/// and [`ExecError::PolicyRefuses`] when the policy lacks `net.egress`.
pub fn admit_egress(read: &impl Fn(&str) -> Option<String>) -> Result<(), ExecError> {
    admit_egress_on(Platform::host(), read)
}

/// [`admit_egress`] on `platform`. Windows sends nothing: `larry model` opens no store, so no
/// refused state directory stops it as one stops every other model call there (larry#962).
fn admit_egress_on(
    platform: Platform,
    read: &impl Fn(&str) -> Option<String>,
) -> Result<(), ExecError> {
    if platform == Platform::Windows {
        return Err(ExecError::ModelRefused {
            platform: platform.name(),
        });
    }
    if policy(read)?.contains(&Scope::NetworkEgress) {
        return Ok(());
    }
    Err(ExecError::PolicyRefuses {
        scope: scope_name(Scope::NetworkEgress),
    })
}

/// Parses a durable policy record. A missing ledger row is remote deny-all.
pub(super) fn policy_names(text: Option<&str>) -> Result<BTreeSet<Scope>, ExecError> {
    let Some(text) = text else {
        return Ok(BTreeSet::new());
    };
    let mut scopes = BTreeSet::new();
    for name in text.split(',') {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        match named_scope(name) {
            Some(scope) => {
                scopes.insert(scope);
            }
            None => {
                return Err(ExecError::BadPolicy {
                    value: name.to_owned(),
                });
            }
        }
    }
    Ok(scopes)
}

/// The scopes one task requires: repository read and process spawn always,
/// file write, model invoke and network egress when the task carries a brief
/// the model writes, and network egress when it asks for its commands' network.
pub(super) fn required_scopes(task: &Task) -> BTreeSet<Scope> {
    let mut scopes = BTreeSet::new();
    scopes.insert(Scope::FileRead);
    scopes.insert(Scope::ProcessSpawn);
    if task.brief().is_some() {
        scopes.insert(Scope::FileWrite);
        scopes.insert(Scope::ModelInvoke);
        scopes.insert(Scope::NetworkEgress);
    }
    if task.network() {
        scopes.insert(Scope::NetworkEgress);
    }
    scopes
}

/// The first required scope, in `Scope` order, the policy does not admit.
fn first_missing(required: &BTreeSet<Scope>, policy: &BTreeSet<Scope>) -> Option<Scope> {
    required
        .iter()
        .copied()
        .find(|scope| !policy.contains(scope))
}

/// The sealed report a gate denial yields: nothing ran, and the report says
/// what the gate refused, in the model-commands denial's exact shape.
fn denied_report(task_id: &str, task_digest: &str, reason: &str, seal: super::Seal<'_>) -> Report {
    Report::sealed(
        lgwks_std::json::json!({
            "task_id": task_id,
            "task_digest": task_digest,
            "diff": null,
            "results": [],
            "denied": [reason],
        }),
        seal.key,
        seal.id,
    )
}

/// The sealed report of a run withdrawn before its first command: its row ends as at any seal
/// (larry#772), and the report names the withdrawal (larry#963).
fn withdrawn_early(
    withdrawal: Option<Withdrawal<'_>>,
    task_id: &str,
    task_digest: &str,
    seal: super::Seal<'_>,
) -> Result<Report, ExecError> {
    if let Some(row) = withdrawal {
        row.end()?;
    }
    Ok(denied_report(task_id, task_digest, WITHDRAWN, seal))
}

/// The instant `clock` reads, placed after the Unix epoch the way the runtime places its tick
/// (a reading is elapsed time since 1970-01-01T00:00Z), so a lease started here and the tick
/// the runtime pins on the same clock are one timeline (larry#436, SD-4).
///
/// # Errors
///
/// [`RuntimeError::ClockOutOfRange`] when the platform's `SystemTime` cannot hold the reading.
pub(super) fn lease_start(clock: &Clock) -> Result<SystemTime, RuntimeError> {
    let elapsed = clock.now();
    SystemTime::UNIX_EPOCH
        .checked_add(elapsed)
        .ok_or(RuntimeError::ClockOutOfRange { elapsed })
}

/// `now + lease` as an instant, or the typed refusal: [`RuntimeError::ClockBeforeEpoch`] for
/// a reading before the epoch, which read as zero once and denied the run as
/// `authority_expired` (larry#515), and [`RuntimeError::ClockOutOfRange`] when the platform
/// cannot hold the sum.
pub(super) fn lease_end(now: SystemTime, lease: Duration) -> Result<SystemTime, RuntimeError> {
    let elapsed = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(RuntimeError::ClockBeforeEpoch)?;
    let total = elapsed.saturating_add(lease);
    SystemTime::UNIX_EPOCH
        .checked_add(total)
        .ok_or(RuntimeError::ClockOutOfRange { elapsed: total })
}

/// What one gated run presents: the scopes it needs, the path its effect binds
/// to, and the document bytes its payload binds to.
pub(super) struct Subject<'a> {
    /// The scopes the run needs.
    pub(super) required: BTreeSet<Scope>,
    /// The repository a task clones, or the directory a session works in.
    pub(super) path: &'a Path,
    /// The task document, or the session's canonical document.
    pub(super) bytes: &'a [u8],
}

/// Admits `subject` to the runtime and runs its body, one effect, only inside
/// the authorized owner call. A denied run returns a sealed report naming the
/// refusal and runs nothing; a runtime failure is a typed error; an admitted
/// run's report (or its own typed failure) is the body's outcome.
pub(super) fn admit_and_run(
    subject: Subject<'_>,
    settings: &Settings,
    task_id: &str,
    task_digest: &str,
    tenant: TenantId,
    seal: super::Seal<'_>,
    run: impl FnOnce() -> Result<Report, ExecError>,
) -> Result<Report, ExecError> {
    let gate = Gate {
        settings,
        task_id,
        task_digest,
        tenant,
        seal,
        clock: crate::runtime::live_clock().map_err(ExecError::Gate)?,
        // A session is stopped by its own person, so none outside it withdraws it.
        withdrawal: None,
        record: None,
    };
    admit_then(subject, gate, run, |report, _| Ok(report))
}

/// What one run is admitted under.
pub(super) struct Gate<'a> {
    /// The executor's settings: the policy, the state directory, the fence action.
    pub(super) settings: &'a Settings,
    /// The run's identity.
    pub(super) task_id: &'a str,
    /// The task document's digest.
    pub(super) task_digest: &'a str,
    /// The state directory's tenant.
    pub(super) tenant: TenantId,
    /// What a denial is sealed under: the tenant's active key id and secret.
    pub(super) seal: super::Seal<'a>,
    /// The clock every lease and tick of this run reads.
    pub(super) clock: Clock,
    /// The row a person withdraws this run by, `None` for a run nobody outside may.
    pub(super) withdrawal: Option<Withdrawal<'a>>,
    /// Where a keyed run keeps its report, `None` for a run with no idempotency key.
    pub(super) record: Option<Record<'a>>,
}

/// The store row of one keyed run, read and written only under the run's lock (larry#834).
#[derive(Clone, Copy)]
pub(super) struct Record<'a> {
    /// The store holding the row.
    pub(super) ledger: &'a Ledger,
    /// The tenant that owns it, as every row carries it.
    pub(super) tenant: &'a str,
    /// The clock the row is aged by.
    pub(super) clock: &'a Clock,
    /// Whether this host swept at an earlier start, so a journal a sibling left for this run
    /// since then is settled here, under the lock (larry#500).
    pub(super) settle_own: bool,
}

/// Admits `subject`, runs `run` as the run's first effect, then hands what it
/// made to `then`, which submits each later effect through the same runtime and
/// journal and returns the report (larry#768).
pub(super) fn admit_then<'env, T: 'env>(
    subject: Subject<'env>,
    gate: Gate<'_>,
    run: impl FnOnce() -> Result<T, ExecError> + 'env,
    then: impl FnOnce(T, &mut steps::Commands<'env, '_>) -> Result<Report, ExecError>,
) -> Result<Report, ExecError> {
    admit(subject, gate, task_settings, run, then)
}

/// [`admit_then`] for a terminal session, whose runtime holds room for each of its steps
/// and model calls (larry#771).
///
/// A session names no idempotency key, so it keeps no keyed record.
pub(super) fn admit_session<'env, T: 'env>(
    subject: Subject<'env>,
    gate: Gate<'_>,
    run: impl FnOnce() -> Result<T, ExecError> + 'env,
    then: impl FnOnce(T, &mut steps::Commands<'env, '_>) -> Result<Report, ExecError>,
) -> Result<Report, ExecError> {
    admit(subject, gate, session_settings, run, then)
}

/// The admission both doors share, under the settings `sized` builds from the policy.
///
/// The run's liveness lock is taken first, before its journal exists, and released after the
/// journal is gone, so no other executor's recovery opens this run's journal (larry#456) and
/// nothing a retry answers from is read outside it (larry#834).
fn admit<'env, T: 'env>(
    subject: Subject<'env>,
    gate: Gate<'_>,
    sized: fn(&BTreeSet<Scope>) -> RuntimeSettings,
    run: impl FnOnce() -> Result<T, ExecError> + 'env,
    then: impl FnOnce(T, &mut steps::Commands<'env, '_>) -> Result<Report, ExecError>,
) -> Result<Report, ExecError> {
    let settings = gate.settings;
    private_tree(&settings.state_dir, &[JOURNALS_DIR]).map_err(ExecError::Journals)?;
    // `None` is a live run with this id.
    let lock = RunLock::take(&settings.state_dir, gate.task_id)?;
    let finished = under_lock(subject, gate, lock.is_some(), sized, run, then);
    // A release fault never hides the task's own outcome: it fails a success, and beside a
    // failure it is an event of its own (larry#515).
    match (lock.map(RunLock::release), finished) {
        (Some(Err(fault)), Ok(_)) => Err(fault),
        (Some(Err(fault)), failed) => {
            settings.faults().emit(Fault::LockKept {
                refused: fault.to_string(),
            });
            failed
        }
        (_, finished) => finished,
    }
}

/// What a keyed run's record answers, under the run's lock: the report the first run kept,
/// or [`ExecError::StillRunning`] beside a live run, after settling the one journal that run
/// left since this host's sweep (larry#834, larry#500). `None` when the run may go on.
fn answered_from_record(
    record: Record<'_>,
    settings: &Settings,
    task_id: &str,
    locked: bool,
) -> Result<Option<Report>, ExecError> {
    // The claim was made before the lock: the first run may have ended in between, and it
    // kept its report before it released the lock (larry#834).
    if let Some(kept) = super::kept_report(record.ledger, settings, record.tenant, task_id)? {
        return Ok(Some(kept));
    }
    if !locked {
        return Err(ExecError::StillRunning);
    }
    if record.settle_own {
        let key = settings.host_key()?.for_start(&settings.state_dir)?;
        let (faults, state, policy) = (settings.faults(), &settings.state_dir, &settings.policy);
        settle_own(faults, state, policy, &key, record.ledger, task_id)?;
    }
    Ok(None)
}

/// [`admit`] under the run's lock; `locked` is whether this call holds it.
fn under_lock<'env, T: 'env>(
    subject: Subject<'env>,
    gate: Gate<'_>,
    locked: bool,
    sized: fn(&BTreeSet<Scope>) -> RuntimeSettings,
    run: impl FnOnce() -> Result<T, ExecError> + 'env,
    then: impl FnOnce(T, &mut steps::Commands<'env, '_>) -> Result<Report, ExecError>,
) -> Result<Report, ExecError> {
    let Gate {
        settings,
        task_id,
        task_digest,
        tenant,
        seal,
        clock,
        withdrawal,
        record,
    } = gate;
    let answered = match record {
        Some(record) => answered_from_record(record, settings, task_id, locked)?,
        None => None,
    };
    if let Some(kept) = answered {
        return Ok(kept);
    }
    // The evidence a dead run left is the store's row, read by key: a run with no idempotency
    // key reads it through the one store this state directory has (larry#502).
    let opened;
    let ledger = match record {
        Some(record) => record.ledger,
        None => {
            opened = settings.ledger()?;
            &opened
        }
    };
    let tenant_text = lgwks_std::hex::encode(tenant.as_bytes());
    if let Some(line) = recovered_evidence(ledger, &tenant_text, task_id)? {
        // This request was already dispatched once and its executor died inside
        // it. The journal it left is the evidence, recovered or refused; the retry
        // answers from it and nothing here reaches the world again (larry#182
        // defect 3, larry#394).
        return Ok(denied_report(task_id, task_digest, line, seal));
    }
    let policy = &settings.policy;
    // The one clock of this run, built once: the lease starts at its reading and the runtime
    // ticks on the same clock, so the expiry and the tick share one timeline (larry#436).
    let now = lease_start(&clock).map_err(ExecError::Gate)?;
    // One settings record decides the policy revision, the admission lease and
    // the security generation the fence starts at, so the executor keeps no
    // copy of any of them (larry#212).
    let run_settings = with_expiry(sized(policy), now).map_err(ExecError::Gate)?;
    #[cfg(test)]
    let run_settings = {
        let mut bounded = run_settings;
        if let Some(capacity) = settings.journal_capacity {
            bounded.journal_capacity = capacity;
        }
        bounded
    };
    let holder = identity::worker_of(&tenant)?;
    let next: owner::Next<'env> = Rc::new(RefCell::new(None));
    let owner = owner::TaskOwner {
        repo: subject.path,
        tenant,
        epoch: run_settings.security_epoch,
        next: Rc::clone(&next),
    };
    let path = journal_path(&settings.state_dir, task_id);
    // A journal already here is a dead run's the recovery kept for a passing fault
    // (larry#394): this retry's failure must never remove that evidence.
    let leftover = path.try_exists().map_err(ExecError::Journals)?;
    // Listed only while this run holds its lock, so a listed task is a live one, and a retry
    // beside a live run never touches that run's row (larry#772).
    let withdrawal = withdrawal.filter(|_| locked);
    if let Some(row) = withdrawal {
        row.begin()?;
    }
    // The executor is this runtime's authentication layer: it takes the one principal issuer
    // as soon as the runtime exists and proves the worker it holds (larry#488).
    let opened = settings
        .host_key()?
        .open(&path, run_settings.journal_capacity)
        .and_then(|journal| restore::<FoldProjection, _>(run_settings, owner, clock, journal))
        .and_then(|mut runtime| {
            let issuer: PrincipalIssuer = runtime.principal_issuer()?;
            Ok((runtime, issuer.authenticate(tenant, holder)))
        });
    let outcome = match opened {
        Ok((mut runtime, principal)) => {
            let mut commands = steps::Commands {
                runtime: &mut runtime,
                next,
                tenant,
                holder,
                principal,
                policy,
                fence_control: settings.fence_control,
                faults: settings.faults(),
                withdrawal,
            };
            let spec = steps::Spec::task(task_id, subject.required, subject.bytes.to_vec());
            commands.effect(spec, run).and_then(|reach| match reach {
                steps::Reach::Ran(value) => then(value, &mut commands),
                // The gate refused the task's own effect: nothing ran, and the sealed
                // report names the refusal.
                steps::Reach::Refused(line) => Ok(denied_report(task_id, task_digest, &line, seal)),
            })
        }
        Err(error) => Err(ExecError::Gate(error)),
    };
    let outcome = match outcome {
        Err(ExecError::Withdrawn) => withdrawn_early(withdrawal, task_id, task_digest, seal),
        other => other,
    };
    // A keyed run's report is durable before the journal that proves the run is removed, so a
    // kill or a full disk between the two never leaves a retry that may run again (larry#834).
    let mut evidence = leftover;
    let outcome = outcome.and_then(|report| {
        let Some(record) = record else {
            return Ok(report);
        };
        let of = (record.tenant, task_id, task_digest);
        let kept = record
            .ledger
            .settle_report(of, false, Ok(report), record.clock.now());
        evidence |= kept.is_err();
        kept
    });
    finish(settings.faults(), &path, outcome, evidence)
}

/// Removes a returned task's journal: its record is now the sealed report the
/// caller holds. A journal the store itself refused is kept, because what it
/// holds is the only evidence of how far the task got, and the next start
/// recovers it. A journal is also `evidence` when a dead run left it before this
/// one opened it, or when the store refused this run's report; a failure then
/// keeps it whatever the failure (larry#394, larry#834). A removal fault never
/// hides the task's own failure: it is an event of its own (larry#515).
pub(super) fn finish(
    faults: &Faults,
    path: &Path,
    outcome: Result<Report, ExecError>,
    evidence: bool,
) -> Result<Report, ExecError> {
    let kept = (evidence && outcome.is_err())
        || matches!(
            outcome,
            Err(ExecError::Gate(
                RuntimeError::Durable(_)
                    | RuntimeError::DurableRepeat { .. }
                    | RuntimeError::DurabilityShort { .. }
                    | RuntimeError::Codec(_)
            )) | Err(ExecError::Unsealed(_))
        );
    if kept {
        return outcome;
    }
    match std::fs::remove_file(path) {
        Ok(()) => outcome,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => outcome,
        Err(error) => match outcome {
            Ok(_) => Err(ExecError::Journals(error)),
            Err(failure) => {
                faults.emit(Fault::JournalKept {
                    entry: path.to_path_buf(),
                    refused: error.to_string(),
                });
                Err(failure)
            }
        },
    }
}

/// Seeded simulations of the admission lease on an injected clock (larry#436).
#[cfg(test)]
#[path = "sim_gate_clock.rs"]
mod sim_clock;

#[cfg(test)]
#[path = "gate_owner_tests.rs"]
mod owner_tests;

/// Seeded simulations of the effects one run submits (larry#768).
#[cfg(all(test, unix))]
#[path = "sim_gate_steps.rs"]
mod sim_steps;

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use crate::contracts::authority::Scope;

    use super::{
        ExecError, Platform, SERVED_TENANTS, admit_egress_on, default_policy, policy_revision,
        task_settings, with_expiry,
    };

    /// The executor's lease and the runtime's tick are one timeline: the live
    /// clock the executor passes reads after 2023, not 1970, and the validity
    /// the runtime is built with sits exactly one configured lease after that
    /// reading (larry#182, larry#212).
    #[test]
    fn the_executors_lease_and_the_runtimes_tick_share_one_timeline()
    -> Result<(), Box<dyn std::error::Error>> {
        let clock = crate::runtime::live_clock()?;
        let tick = SystemTime::UNIX_EPOCH
            .checked_add(clock.now())
            .ok_or("tick instant overflow")?;
        let anchored = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(1_700_000_000))
            .ok_or("anchor instant overflow")?;
        assert!(
            tick > anchored,
            "the live clock is anchored after 2023, not at 1970: {tick:?}"
        );
        let run_settings = with_expiry(task_settings(&default_policy()), tick)?;
        let gap = run_settings.validity.valid_until.duration_since(tick)?;
        assert_eq!(
            gap, run_settings.lease,
            "the validity sits one configured lease after the tick"
        );
        Ok(())
    }

    /// The executor's settings name the tenants one state directory serves, so
    /// the runtime's shared caps divide by a value the shipped task path sets,
    /// not by a default nothing reached (larry#333, SD-1).
    #[test]
    fn task_settings_name_the_tenants_the_executor_serves() -> Result<(), Box<dyn std::error::Error>>
    {
        let settings = task_settings(&default_policy());
        assert_eq!(
            settings.max_tenants, SERVED_TENANTS,
            "the task settings carry the tenant count"
        );
        assert_eq!(SERVED_TENANTS, 1, "one state directory is one tenant");
        let tick = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(1_700_000_000))
            .ok_or("tick instant overflow")?;
        let carried = with_expiry(settings, tick)?;
        assert_eq!(
            carried.max_tenants, 1,
            "the settings a task runs under carry it"
        );
        Ok(())
    }

    /// The policy revision is a fact about the policy record, not a constant:
    /// the same admitted set yields the same revision, and one more scope
    /// yields a different one (larry#212).
    #[test]
    fn task_settings_derive_the_revision_from_the_policy_record() {
        let first = task_settings(&default_policy());
        let again = task_settings(&default_policy());
        assert_eq!(
            first.policy.revision(),
            again.policy.revision(),
            "the same policy record yields the same revision"
        );

        let mut widened = default_policy();
        widened.insert(Scope::ModelCommand);
        assert_ne!(
            policy_revision(&default_policy()),
            policy_revision(&widened)
        );
    }

    /// `larry model` sends nothing on Windows, whatever the policy says or fails to say
    /// (larry#962).
    #[test]
    fn sim_no_policy_sends_a_prompt_from_windows() {
        for policy in [None, Some("net.egress"), Some(""), Some("no such scope")] {
            let read = |_: &str| policy.map(String::from);
            assert!(
                matches!(
                    admit_egress_on(Platform::Windows, &read),
                    Err(ExecError::ModelRefused {
                        platform: "windows"
                    })
                ),
                "{policy:?}"
            );
            assert_eq!(
                admit_egress_on(Platform::Linux, &read).is_ok(),
                matches!(policy, None | Some("net.egress")),
                "{policy:?} off Windows"
            );
        }
    }
}
