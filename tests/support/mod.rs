//! Shared fixtures for the runtime's public-interface falsifiers.
//!
//! These build *real* `larry_demo::contracts` values and drive the runtime through
//! its public surface only. They are not owner evidence: nothing here reaches
//! Moo, Sentinel, Nova or a network, and the owner is always the scripted
//! fixture double in `larry_demo::runtime::owner::fixture`.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use larry_demo::contracts::authority::{BudgetUnit, Scope};
use larry_demo::contracts::command::{Command, CommandAcceptance, CommandContent, CommandKind};
use larry_demo::contracts::effect::{EffectOutcome, ReconciliationStrategy};
use larry_demo::contracts::ids::{CommandId, OperationId, RunId, TenantId, WorkerId};
use larry_demo::contracts::replay::{CapabilitySnapshot, PolicySnapshot, ValiditySnapshot};
use larry_demo::contracts::state::RunState;
use larry_demo::runtime::error::RuntimeError;
use larry_demo::runtime::owner::EffectOwner;
use larry_demo::runtime::owner::fixture::ScriptedOwner;
use larry_demo::runtime::payload::WorkProposal;
use larry_demo::runtime::projection::{FoldProjection, ProjectionBackend};
use larry_demo::runtime::protocol::{
    MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, PrincipalIssuer, ProtocolCapability, ProtocolOffer,
    ProtocolVersionRange,
};
use larry_demo::runtime::{DisplayedEffect, Runtime, RuntimeSettings};
use lgwks_bot::kernel::clock::Clock;

#[path = "temp_dir.rs"]
pub(crate) mod temp_dir;

#[path = "admitted.rs"]
pub(crate) mod admitted;
use admitted::admitted;

/// The resident set of `pid` in KiB, read from the process's own counters
/// without spawning anything (larry#415): on Linux the kernel's status file
/// already holds `VmRSS` in KiB, and `ps` stays the fallback where there is
/// no `/proc`. A process that is gone, or a status with no `VmRSS` line, is
/// an error, like a `ps` that reports nothing.
///
/// # Errors
///
/// The status file or `ps` cannot be read, or neither names a resident set.
pub(crate) fn rss_kib(pid: &str) -> Result<u64, Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
        for line in status.lines() {
            let mut fields = line.split_whitespace();
            if fields.next() == Some("VmRSS:") {
                let kib: u64 = fields.next().ok_or("no VmRSS value")?.parse()?;
                if fields.next() == Some("kB") {
                    return Ok(kib);
                }
                return Err("VmRSS is not in kB".into());
            }
        }
        Err("no VmRSS line".into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", pid])
            .output()?;
        Ok(String::from_utf8(output.stdout)?.trim().parse()?)
    }
}

/// The sampler reads the process it runs in: a live pid has a resident set
/// in KiB, and a pid no process holds is an error, like a `ps` that reports
/// nothing (larry#415).
#[test]
fn rss_kib_names_the_calling_process() -> Result<(), Box<dyn std::error::Error>> {
    let rss = rss_kib(&std::process::id().to_string())?;
    assert!(
        rss > 0 && rss < 10_000_000,
        "a test process holds KiB, not bytes and not nothing: {rss}"
    );
    assert!(
        rss_kib("999999999").is_err(),
        "a pid no process holds is refused"
    );
    Ok(())
}

/// The alias the tests use for the concrete runtime under test.
pub(crate) type TestRuntime = Runtime<FoldProjection, ScriptedOwner>;

thread_local! {
    /// The seed every fixture identity and the epoch are drawn under. Zero is
    /// the unseeded world the non-simulation falsifiers run in.
    static SEED: Cell<u64> = const { Cell::new(0) };
}

/// Puts the previous seed back when a seeded scope ends, early returns included.
struct Restore(u64);

impl Drop for Restore {
    fn drop(&mut self) {
        SEED.with(|cell| cell.set(self.0));
    }
}

/// Runs `body` with every identity fixture and [`epoch`] drawn from `seed`.
///
/// The scope is synchronous on the caller's thread, so no other test and no
/// other thread observes the seed.
pub(crate) fn seeded<T>(seed: u64, body: impl FnOnce() -> T) -> T {
    let _restore = Restore(SEED.with(|cell| cell.replace(seed)));
    body()
}

/// Sixteen identity bytes for `byte` under the current seed: `byte` leads, so
/// identities keep their relative order under every seed, and the seed is
/// folded into the tail, so each seed draws its own identity universe. Seed
/// zero yields `[byte; 16]`.
fn id_bytes(byte: u8) -> [u8; 16] {
    let mut bytes = [byte; 16];
    let salt = SEED.with(Cell::get).to_be_bytes();
    for (slot, mix) in bytes.iter_mut().skip(8).zip(salt) {
        *slot ^= mix;
    }
    bytes
}

/// The pinned instant every test starts from, shifted by the seed in seconds.
pub(crate) fn epoch() -> Result<SystemTime, Box<dyn std::error::Error>> {
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(1_700_000_000))
        .and_then(|base| base.checked_add(Duration::from_secs(SEED.with(Cell::get))))
        .ok_or_else(|| "fixture epoch is outside the platform time range".into())
}

/// The estate's virtual clock placed at [`epoch`]: the runtime reads it as elapsed time since
/// the Unix epoch, and nothing moves it but an explicit `advance` (larry#74).
pub(crate) fn clock() -> Result<Clock, Box<dyn std::error::Error>> {
    Ok(Clock::virtual_at(
        epoch()?.duration_since(SystemTime::UNIX_EPOCH)?,
    ))
}

/// A run identifier from one byte.
pub(crate) fn run(byte: u8) -> RunId {
    admitted(RunId::from_bytes, id_bytes(byte))
}

/// A tenant identifier from one byte.
pub(crate) fn tenant(byte: u8) -> TenantId {
    admitted(TenantId::from_bytes, id_bytes(byte))
}

/// An operation identifier from one byte.
pub(crate) fn operation(byte: u8) -> OperationId {
    admitted(OperationId::from_bytes, id_bytes(byte))
}

/// A command identifier from one byte.
pub(crate) fn command_id(byte: u8) -> CommandId {
    admitted(CommandId::from_bytes, id_bytes(byte))
}

/// The pinned validity window the tests use: valid for an hour from [`epoch`].
pub(crate) fn validity() -> Result<ValiditySnapshot, Box<dyn std::error::Error>> {
    Ok(ValiditySnapshot::new(
        epoch()?
            .checked_add(Duration::from_secs(3_600))
            .ok_or("fixture validity overflow")?,
    ))
}

/// Settings allowing `allowed` under a policy that permits it, with `capable`
/// as the worker's capabilities and `budget` requests reserved.
pub(crate) fn settings(
    allowed: &[Scope],
    capable: &[Scope],
    budget: u64,
) -> Result<RuntimeSettings, Box<dyn std::error::Error>> {
    Ok(RuntimeSettings::with_defaults(
        PolicySnapshot::new(1, allowed.iter().copied().collect()),
        CapabilitySnapshot::new(capable.iter().copied().collect()),
        validity()?,
        BudgetUnit::Requests,
        budget,
    ))
}

/// The offer a headless client of `tenant` presents: it submits commands and
/// serves no question.
pub(crate) fn headless(tenant: TenantId) -> ProtocolOffer {
    ProtocolOffer::new(
        tenant,
        ProtocolVersionRange::new(MIN_PROTOCOL_VERSION, MAX_PROTOCOL_VERSION),
        BTreeSet::from([ProtocolCapability::SubmitCommand]),
        true,
        false,
    )
}

/// The offer a client of `tenant` with a human at it presents: `issuer` proves
/// the human is `principal` (larry#488).
pub(crate) fn human_as(
    issuer: &PrincipalIssuer,
    tenant: TenantId,
    principal: WorkerId,
) -> ProtocolOffer {
    ProtocolOffer::new(
        tenant,
        ProtocolVersionRange::new(MIN_PROTOCOL_VERSION, MAX_PROTOCOL_VERSION),
        BTreeSet::from([
            ProtocolCapability::SubmitCommand,
            ProtocolCapability::HumanQuestion,
        ]),
        false,
        false,
    )
    .authenticated(issuer.authenticate(tenant, principal))
}

/// A headless client of the runtime's one ingress, `submit_protocol`
/// (larry#485).
pub(crate) trait Client {
    /// Submits `command`, with the effect shown for it if any, under its own
    /// tenant's [`headless`] offer and says how the door accepted it.
    ///
    /// # Errors
    ///
    /// The door's typed refusal.
    fn submit_shown(
        &mut self,
        command: Command,
        shown: Option<DisplayedEffect>,
    ) -> Result<CommandAcceptance, RuntimeError>;

    /// [`Client::submit_shown`] with nothing shown.
    ///
    /// # Errors
    ///
    /// The door's typed refusal.
    fn submit(&mut self, command: Command) -> Result<CommandAcceptance, RuntimeError> {
        self.submit_shown(command, None)
    }
}

impl<P, O> Client for Runtime<P, O>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    fn submit_shown(
        &mut self,
        command: Command,
        shown: Option<DisplayedEffect>,
    ) -> Result<CommandAcceptance, RuntimeError> {
        self.submit_protocol(&headless(command.tenant()), command, shown)
            .map(|(acceptance, _version)| acceptance)
    }
}

/// A runtime over the scripted owner `owner`.
///
/// # Errors
///
/// Cannot fail for the settings this helper builds, but the constructor is
/// fallible and the error is propagated rather than discarded.
pub(crate) fn runtime_with(
    owner: ScriptedOwner,
    allowed: &[Scope],
    capable: &[Scope],
    budget: u64,
) -> Result<TestRuntime, Box<dyn std::error::Error>> {
    Ok(Runtime::new(
        settings(allowed, capable, budget)?,
        owner,
        clock()?,
    )?)
}

/// A runtime whose owner has nothing scripted and therefore reports unknown
/// forever, with `allowed`/`capable` permitting `FileRead` and a budget of 100.
///
/// # Errors
///
/// As [`runtime_with`].
pub(crate) fn runtime() -> Result<TestRuntime, Box<dyn std::error::Error>> {
    runtime_with(
        ScriptedOwner::new(),
        &[Scope::FileRead],
        &[Scope::FileRead],
        100,
    )
}

/// The proposal body for one unit of work.
pub(crate) fn proposal(
    run: RunId,
    tenant: TenantId,
    operation: OperationId,
    scopes: &[Scope],
    cost: u64,
    strategy: ReconciliationStrategy,
) -> WorkProposal {
    WorkProposal::new(
        run,
        tenant,
        operation,
        scopes.iter().copied().collect::<BTreeSet<_>>(),
        cost,
        BudgetUnit::Requests,
        strategy,
    )
}

/// A command of `kind` carrying `body`, in the tenant the body declares.
fn command_of(
    kind: CommandKind,
    id: CommandId,
    body: &WorkProposal,
) -> Result<Command, Box<dyn std::error::Error>> {
    let payload = lgwks_std::json::to_vec(body)?;
    Ok(Command::new(
        id,
        body.tenant(),
        Vec::new(),
        CommandContent::new(kind, payload.into_boxed_slice()),
    )?)
}

/// A `Submit` command carrying `body`.
///
/// # Errors
///
/// Returns the contract's ordering error for an over-long causal-parent list,
/// which cannot happen here but is not silently discarded.
pub(crate) fn submit(
    id: CommandId,
    body: &WorkProposal,
) -> Result<Command, Box<dyn std::error::Error>> {
    command_of(CommandKind::Submit, id, body)
}

/// A `Submit` of one file read by tenant `byte`, on its own run and operation
/// and under the command identity of `byte`.
///
/// # Errors
///
/// As [`submit`].
pub(crate) fn file_read(byte: u8) -> Result<Command, Box<dyn std::error::Error>> {
    let body = proposal(
        run(byte),
        tenant(byte),
        operation(byte),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    submit(command_id(byte), &body)
}

/// A `Cancel` command carrying `body`.
///
/// # Errors
///
/// As [`submit`].
pub(crate) fn cancel(
    id: CommandId,
    body: &WorkProposal,
) -> Result<Command, Box<dyn std::error::Error>> {
    command_of(CommandKind::Cancel, id, body)
}

/// A success outcome for `operation`.
pub(crate) fn succeeded(operation: OperationId) -> EffectOutcome {
    EffectOutcome::Succeeded { operation }
}

/// An ambiguous outcome for `operation`.
pub(crate) fn unknown(operation: OperationId) -> EffectOutcome {
    EffectOutcome::Unknown { operation }
}

/// Asserts the run reached exactly the expected state.
///
/// # Errors
///
/// Returns an error when the run is untracked or the state differs, naming
/// both values.
pub(crate) fn assert_state(
    projection: &impl ProjectionBackend,
    run: RunId,
    expected: RunState,
) -> Result<(), Box<dyn std::error::Error>> {
    let actual = projection
        .run_state(run)
        .ok_or_else(|| format!("run {run} is not tracked"))?;
    if actual != expected {
        return Err(format!("run {run}: expected {expected}, got {actual}").into());
    }
    Ok(())
}

/// Shared fixtures preserve command identity, cancellation and unknown outcomes.
#[test]
fn fixture_contracts() -> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = runtime()?;
    let issuer = runtime.principal_issuer()?;
    let worker = admitted(WorkerId::from_bytes, [1; 16]);
    assert_ne!(
        human_as(&issuer, tenant(1), worker),
        headless(tenant(1)),
        "a client with a human at it is not the headless one"
    );
    let body = proposal(
        run(1),
        tenant(1),
        operation(1),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    assert_eq!(unknown(body.operation()).operation(), body.operation());
    assert_eq!(succeeded(body.operation()).operation(), body.operation());
    let command = cancel(command_id(1), &body)?;
    assert_eq!(command.id(), command_id(1));
    assert_eq!(command.content().kind(), CommandKind::Cancel);
    assert_eq!(
        submit(command_id(2), &body)?.content().kind(),
        CommandKind::Submit
    );
    assert_eq!(file_read(2)?.id(), command_id(2));
    runtime.submit(command)?;
    let tick = runtime.tick()?;
    assert_eq!(tick.admitted(), &[command_id(1)]);
    assert_state(runtime.projection(), run(1), RunState::Cancelled)?;
    assert!(
        assert_state(runtime.projection(), run(2), RunState::Cancelled).is_err(),
        "an untracked run is an error, never a match"
    );
    assert_eq!(tick.receipts(), &[]);
    assert_eq!(
        run(7),
        admitted(RunId::from_bytes, [7; 16]),
        "seed zero is unseeded"
    );
    let (seeded_run, seeded_epoch) = seeded(3, || {
        Ok::<_, Box<dyn std::error::Error>>((run(7), epoch()?))
    })?;
    assert_ne!(seeded_run, run(7), "a seed draws its own identities");
    assert_ne!(seeded_epoch, epoch()?, "a seed shifts the epoch");
    assert_eq!(
        run(7),
        admitted(RunId::from_bytes, [7; 16]),
        "the seed is restored after its scope"
    );
    Ok(())
}
