//! `POST /t/{tenant}/tasks`: a task submitted over HTTP (larry#835, E47, ADR 0228).
//!
//! The edge admits the tenant's bearer key and hands the body to a command on its own
//! pool, so a run holds no tenant's worker. The [`Door`] refuses, in this order and before
//! the executor opens anything: a body that is not a protocol offer and a task, an offer
//! this runtime does not speak, a task it cannot read or that names no idempotency key,
//! and a tenant or a host at its running cap. What is left runs through the executor's
//! remote door, whose gate submits each effect through `submit_protocol` and keeps one
//! sealed report per key, so a retry reads that report and runs nothing.
//!
//! The same door and pool answer a tenant's list and read of its receipts
//! ([`super::receipts`], larry#836) and its `POST /t/{tenant}/tasks/cancel`
//! (larry#837, ADR 0262): the route writes which of them a command asks. A cancel
//! carries the task it submitted, from which the executor derives that tenant's
//! keyed run id, and goes through the one withdrawal fence `larry withdraw` uses.
//!
//! The operator owns these:
//!
//! | Metric | Unit | Alert |
//! |---|---|---|
//! | `served_total` of `/tasks` | submits answered, by tenant | none |
//! | `served_total` of `/tasks/cancel` | cancels answered, by tenant | none |
//! | `a submit of <tenant> failed` or `a cancel of <tenant> failed` on standard error | host faults | any |

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::runtime::protocol::{
    MAX_PROTOCOL_BACKOFF_TICKS, MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, ProtocolCapability,
    ProtocolVersionRange, agreed_version,
};
use lgwks_macros::Error;
use lgwks_runtime::app::{
    App, CommandLimits, Effect, EffectResult, Method, OnInput, Principal, Provider, ReplyTag,
};
use lgwks_runtime::kernel::cap::Cap;
use lgwks_runtime::rt::edge::MAX_BODY_BYTES;
use lgwks_std::json::{Value, json};

use super::observe::{Observed, PoolRoute, report};
use super::receipts;
use super::workspace as workspace_route;
use crate::executor::{
    ExecError, Report, Settings, Shelves, Task, execute, named_tenant, withdraw_keyed,
};
use crate::model::RouteError;

/// The submit route's path below the tenant prefix.
pub(super) const PATH: &str = "/tasks";

/// The cancel route's path below the tenant prefix.
pub(super) const CANCEL_PATH: &str = "/tasks/cancel";

/// The name of the handler a command's answer goes to.
const TAG: &str = "tasks";

/// The cap the edge asks of an app that runs commands.
const COMMAND_CAP: &str = "app.command";

/// Runs the host has at once; a run is a clone and its commands.
const HOST_RUNS: usize = 32;

/// Runs one tenant has at once.
const TENANT_RUNS: usize = 8;

/// Threads submits are answered on: more than [`HOST_RUNS`], so a refusal never waits
/// behind the runs.
const THREADS: usize = 64;

/// Submits the host holds, queued and running.
const HELD: usize = 1_024;

/// Submits one tenant holds, queued and running.
const TENANT_HELD: usize = 128;

/// How long a request is held before the edge answers `504`. The run goes on, and a retry
/// with its key reads the report.
const HOLD: Duration = Duration::from_secs(300);

const _: () = assert!(
    THREADS > HOST_RUNS && TENANT_HELD > TENANT_RUNS,
    "a refusal is answered while the runs hold their caps"
);

/// Reads one variable of the host's environment.
type Env = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What a command asks of the door. The route writes it as the command's first byte, so
/// no body a client sends chooses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// Run a task.
    Submit,
    /// List the tenant's receipts.
    List,
    /// Read one of them.
    Read,
    /// Read the tenant's work board.
    Board,
    /// Continue one of the board's tasks.
    Continue,
    /// Withdraw a running task.
    Cancel,
}

impl Ask {
    /// The byte that says this ask.
    const fn byte(self) -> u8 {
        match self {
            Self::Submit => b's',
            Self::List => b'l',
            Self::Read => b'r',
            Self::Board => b'b',
            Self::Continue => b'c',
            Self::Cancel => b'w',
        }
    }

    /// The route its answers are counted under.
    const fn route(self) -> PoolRoute {
        match self {
            Self::Submit => PoolRoute::Tasks,
            Self::List => PoolRoute::Receipts,
            Self::Read => PoolRoute::Receipt,
            Self::Board | Self::Continue => PoolRoute::Workspace,
            Self::Cancel => PoolRoute::Cancel,
        }
    }

    /// The command's bytes: the ask, then `body`.
    fn framing(self, body: &[u8]) -> Vec<u8> {
        let mut framed = vec![self.byte()];
        framed.extend_from_slice(body);
        framed
    }

    /// The ask and body a command's bytes hold.
    fn unframing(framed: &[u8]) -> Option<(Self, &[u8])> {
        let (&byte, body) = framed.split_first()?;
        [
            Self::Submit,
            Self::List,
            Self::Read,
            Self::Board,
            Self::Continue,
            Self::Cancel,
        ]
        .into_iter()
        .find(|ask| ask.byte() == byte)
        .map(|ask| (ask, body))
    }
}

/// `app` with the submit, cancel, receipt and workspace routes. A route hands its body whole
/// to the command pool, and a [`Door`] over `env` answers it there, counting each answer in
/// `observed`.
pub(super) fn mount(
    app: App<()>,
    env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    observed: &Arc<Observed>,
) -> App<()> {
    let routes = [
        (Method::POST, PATH, Ask::Submit),
        (Method::POST, CANCEL_PATH, Ask::Cancel),
        (Method::GET, receipts::LIST_PATH, Ask::List),
        (Method::POST, receipts::LIST_PATH, Ask::List),
        (Method::POST, receipts::READ_PATH, Ask::Read),
        (Method::GET, workspace_route::PATH, Ask::Board),
        (Method::POST, workspace_route::PATH, Ask::Continue),
    ];
    routes
        .into_iter()
        .fold(app, |app, (method, path, ask)| {
            app.route_as(
                method,
                path,
                move |_: &mut (), _: &Principal, body: Value| vec![handed(ask, &body)],
            )
        })
        .on(ReplyTag::new(TAG), |_: &mut (), input: &OnInput| {
            let (status, body) = unframed(input.result());
            vec![Effect::reply(status, body)]
        })
        .grant(Cap::new(COMMAND_CAP))
        .provider(Door::new(Arc::new(env), Arc::clone(observed)))
        .command_limits(CommandLimits::new(THREADS, HELD, TENANT_HELD, HOLD))
}

/// A route's one effect: its ask and body, handed whole to the command pool.
fn handed(ask: Ask, body: &Value) -> Effect {
    Effect::Command {
        body: ask.framing(body.to_string().as_bytes()).into_boxed_slice(),
        reply_to: ReplyTag::new(TAG),
    }
}

/// The request's status and body from the command's answer: what [`Door`] framed, else
/// `503`.
fn unframed(result: &EffectResult) -> (u16, Vec<u8>) {
    if let EffectResult::Value(ref framed) = *result
        && let Some((status, body)) = framed.split_first_chunk::<2>()
    {
        return (u16::from_be_bytes(*status), body.to_vec());
    }
    let unavailable = Answer::refused(503, "unavailable", "retry with the same idempotency_key");
    (unavailable.status, unavailable.body)
}

/// One answer: its status and JSON body.
#[derive(Debug)]
pub(super) struct Answer {
    /// The HTTP status.
    status: u16,
    /// The body.
    body: Vec<u8>,
}

impl Answer {
    /// `status` with `body`.
    pub(super) fn json(status: u16, body: &Value) -> Self {
        Self {
            status,
            body: body.to_string().into_bytes(),
        }
    }

    /// A refusal: its code and what the client can do about it.
    pub(super) fn refused(status: u16, error: &str, detail: &str) -> Self {
        Self::json(status, &json!({ "error": error, "detail": detail }))
    }

    /// The bytes a command answers with: the status, then the body.
    fn framed(self) -> Vec<u8> {
        let mut framed = self.status.to_be_bytes().to_vec();
        framed.extend_from_slice(&self.body);
        framed
    }
}

/// What a submit body carries.
#[derive(Debug)]
struct Submission {
    /// The versions the client speaks.
    versions: ProtocolVersionRange,
    /// The capabilities it offers that this host knows.
    capabilities: BTreeSet<ProtocolCapability>,
    /// The task document, as [`task_of`] reads it.
    task: Vec<u8>,
}

/// What a submit body lacks.
#[derive(Debug, Error)]
enum BodyFault {
    /// The command's body did not read back as JSON.
    #[error("the body is not JSON: {0}")]
    NotJson(#[source] lgwks_std::json::Error),
    /// No `protocol` member.
    #[error("protocol is missing")]
    NoProtocol,
    /// A bound of the version range is absent or not a 16-bit number.
    #[error("protocol.{0} is not a version number")]
    Version(&'static str),
    /// The capabilities are not a list of names.
    #[error("protocol.capabilities is not a list of names")]
    Capabilities,
    /// No `task` member.
    #[error("task is missing")]
    NoTask,
}

/// The version number `protocol` holds at `name`.
fn version(protocol: &Value, name: &'static str) -> Result<u16, BodyFault> {
    let number = protocol
        .get(name)
        .and_then(Value::as_u64)
        .ok_or(BodyFault::Version(name))?;
    match u16::try_from(number) {
        Ok(version) => Ok(version),
        Err(std::num::TryFromIntError { .. }) => Err(BodyFault::Version(name)),
    }
}

impl Submission {
    /// The offer and the task `body` carries, or what it lacks.
    fn read(body: &[u8]) -> Result<Self, BodyFault> {
        let document: Value = lgwks_std::json::from_slice(body).map_err(BodyFault::NotJson)?;
        let protocol = document.get("protocol").ok_or(BodyFault::NoProtocol)?;
        let versions =
            ProtocolVersionRange::new(version(protocol, "min")?, version(protocol, "max")?);
        let offered = protocol
            .get("capabilities")
            .and_then(Value::as_array)
            .ok_or(BodyFault::Capabilities)?;
        let mut capabilities = BTreeSet::new();
        for capability in offered {
            match capability.as_str() {
                Some("submit_command") => {
                    capabilities.insert(ProtocolCapability::SubmitCommand);
                }
                Some("human_question") => {
                    capabilities.insert(ProtocolCapability::HumanQuestion);
                }
                // A capability this host does not know is one it will not use.
                Some(_) => {}
                None => return Err(BodyFault::Capabilities),
            }
        }
        let task = task_of(&document)?;
        Ok(Self {
            versions,
            capabilities,
            task,
        })
    }
}

/// The task document a body's `document` carries, with its members in their one sorted
/// order, so a retry and a cancel have the digest of the submit however the client
/// ordered them.
fn task_of(document: &Value) -> Result<Vec<u8>, BodyFault> {
    let task = document.get("task").ok_or(BodyFault::NoTask)?;
    Ok(task.to_string().into_bytes())
}

/// The keyed task `bytes` hold, confined as every task over HTTP is, or the answer that
/// refuses it.
fn keyed(bytes: &[u8]) -> Result<Task, Answer> {
    match Task::parse(bytes) {
        Ok(task) if task.idempotency_key().is_some() => Ok(task.confining_acceptance()),
        Ok(_) => Err(Answer::refused(
            400,
            "task",
            "an HTTP task names an idempotency_key, so a retry never runs it twice",
        )),
        Err(cause) => Err(Answer::refused(400, "task", &cause.to_string())),
    }
}

/// The runs in flight, in all and per tenant. A tenant with none has no entry, so the
/// table never outgrows [`HOST_RUNS`].
#[derive(Debug, Default)]
struct Running {
    /// Runs in flight.
    total: usize,
    /// Runs in flight per tenant.
    by_tenant: BTreeMap<Box<str>, usize>,
}

impl Running {
    /// Counts one more run of `tenant`, or the cap it or the host is at.
    fn take(&mut self, tenant: &str) -> Result<(), usize> {
        let own = match self.by_tenant.get(tenant) {
            Some(&own) => own,
            None => 0,
        };
        if own >= TENANT_RUNS {
            return Err(TENANT_RUNS);
        }
        if self.total >= HOST_RUNS {
            return Err(HOST_RUNS);
        }
        self.total = self.total.saturating_add(1);
        self.by_tenant
            .insert(Box::from(tenant), own.saturating_add(1));
        Ok(())
    }

    /// Gives back one run of `tenant`.
    fn give(&mut self, tenant: &str) {
        self.total = self.total.saturating_sub(1);
        match self.by_tenant.get_mut(tenant) {
            Some(own) if *own > 1 => *own = own.saturating_sub(1),
            Some(_) | None => {
                self.by_tenant.remove(tenant);
            }
        }
    }
}

/// One run's place under the caps, given back when it is dropped.
#[derive(Debug)]
struct Slot<'door> {
    /// The counts the place is in.
    running: &'door Mutex<Running>,
    /// Whose it is.
    tenant: &'door str,
}

/// The counts. Every holder only adds to or takes from them, so a state left by a panicked
/// holder is still whole.
fn counts(running: &Mutex<Running>) -> MutexGuard<'_, Running> {
    match running.lock() {
        Ok(counts) => counts,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        counts(self.running).give(self.tenant);
    }
}

/// The sealed report `bytes` of the run `task_id` of `task_digest` as the answer, byte for
/// byte. One past the edge's body ceiling is named by those ids and never cut.
pub(super) fn reported(bytes: &[u8], task_id: Option<&str>, task_digest: Option<&str>) -> Answer {
    if bytes.len() <= MAX_BODY_BYTES {
        return Answer {
            status: 200,
            body: bytes.to_vec(),
        };
    }
    Answer::json(
        500,
        &json!({
            "error": "report_too_large",
            "task_id": task_id,
            "task_digest": task_digest,
            "bytes": bytes.len(),
            "ceiling": MAX_BODY_BYTES,
        }),
    )
}

/// The answer to a run of `tenant` the executor refused. A cause the client made is told
/// to it; any other goes to the operator's standard error and the client gets a code.
fn failed(tenant: &str, cause: &ExecError) -> Answer {
    let Some((status, error)) = told(cause) else {
        return host_fault("submit", tenant, cause);
    };
    Answer::refused(status, error, &cause.to_string())
}

/// The status and code a client is told for a `cause` it made; `None` is the host's own.
fn told(cause: &ExecError) -> Option<(u16, &'static str)> {
    let rows = [
        (
            matches!(cause, ExecError::StillRunning),
            409,
            "still_running",
        ),
        (
            matches!(cause, ExecError::Route(RouteError::NoRoute)),
            409,
            "no_route",
        ),
        (
            matches!(cause, ExecError::PastCeiling { .. }),
            403,
            "past_ceiling",
        ),
        (
            matches!(
                cause,
                ExecError::RepoNotAllowed { .. }
                    | ExecError::RepoPath { .. }
                    | ExecError::RepoInsideState { .. }
                    | ExecError::NotARepo { .. }
                    | ExecError::BadBase { .. }
            ),
            403,
            "repository_refused",
        ),
        (
            matches!(cause, ExecError::ReportQuota { .. }),
            429,
            "report_quota",
        ),
        (matches!(cause, ExecError::Task(_)), 400, "task"),
    ];
    rows.into_iter()
        .find_map(|(hit, status, error)| hit.then_some((status, error)))
}

/// The answer to `tenant`'s `ask` that failed for `cause`, the host's own: the cause goes
/// to the operator's standard error and the client gets a code.
pub(super) fn host_fault(ask: &str, tenant: &str, cause: &ExecError) -> Answer {
    report(&format_args!("a {ask} of {tenant} failed: {cause}"));
    Answer::refused(500, "host_fault", "the host's operator has the cause")
}

/// The command service behind the submit route.
struct Door {
    /// The host's environment; a run reads it with its tenant named.
    env: Env,
    /// The runs in flight.
    running: Mutex<Running>,
    /// Where each answer is counted.
    observed: Arc<Observed>,
    /// The store connections every request's settings lease, kept for the door's life
    /// so a request never reopens a store another one opened (larry#910).
    shelves: Shelves,
    /// Each keyed tenant's workspace view and its coordinator (larry#484, ADR 0258).
    workspace: workspace_route::Host,
}

impl Door {
    /// A door over the host's `env`, counting its answers in `observed`.
    fn new(env: Env, observed: Arc<Observed>) -> Self {
        Self {
            env,
            running: Mutex::default(),
            observed,
            shelves: Shelves::of_host(),
            workspace: workspace_route::Host::default(),
        }
    }

    /// The one store pool this door leases from, so a test can prove which asks lease it.
    #[cfg(all(test, unix))]
    pub(super) const fn shelves(&self) -> &Shelves {
        &self.shelves
    }

    /// A place for one run of `tenant`, or the cap it or the host is at.
    fn slot<'door>(&'door self, tenant: &'door str) -> Result<Slot<'door>, usize> {
        counts(&self.running).take(tenant)?;
        Ok(Slot {
            running: &self.running,
            tenant,
        })
    }

    /// The host's environment with `tenant` named, as the executor reads it.
    fn named(
        &self,
        tenant: &str,
    ) -> impl Fn(&str) -> Option<String> + Send + Sync + 'static + use<> {
        let env = Arc::clone(&self.env);
        let tenant = String::from(tenant);
        move |name: &str| {
            if name == "LARRY_TENANT" {
                Some(tenant.clone())
            } else {
                env(name)
            }
        }
    }

    /// Runs `task` as `tenant` through the executor's remote door.
    fn run(&self, tenant: &str, task: &Task) -> Result<Report, ExecError> {
        let shelves = self.shelves.clone();
        execute(
            task,
            &Settings::remote_shelved(self.named(tenant), shelves)?,
        )
    }

    /// The answer to `tenant`'s submit of `body`.
    fn submit(&self, tenant: &str, body: &[u8]) -> Answer {
        let submission = match Submission::read(body) {
            Ok(submission) => submission,
            Err(fault) => return Answer::refused(400, "bad_request", &fault.to_string()),
        };
        let supported = ProtocolVersionRange::new(MIN_PROTOCOL_VERSION, MAX_PROTOCOL_VERSION);
        if let Err(refused) =
            agreed_version(submission.versions, &submission.capabilities, supported)
        {
            return Answer::json(
                400,
                &json!({
                    "error": "protocol",
                    "detail": refused.to_string(),
                    "supported": { "min": MIN_PROTOCOL_VERSION, "max": MAX_PROTOCOL_VERSION },
                }),
            );
        }
        let task = match keyed(&submission.task) {
            Ok(task) => task,
            Err(refused) => return refused,
        };
        let _held = match self.slot(tenant) {
            Ok(held) => held,
            Err(capacity) => {
                return Answer::json(
                    429,
                    &json!({
                        "error": "overloaded",
                        "capacity": capacity,
                        "retry_after_ticks": MAX_PROTOCOL_BACKOFF_TICKS,
                    }),
                );
            }
        };
        match self.run(tenant, &task) {
            Ok(sealed) => {
                let named = |member| sealed.json().get(member).and_then(Value::as_str);
                reported(sealed.bytes(), named("task_id"), named("task_digest"))
            }
            Err(cause) => failed(tenant, &cause),
        }
    }

    /// The answer to `tenant`'s cancel of the task `body` carries: the one withdrawal
    /// fence `larry withdraw` uses, over the run that submitting that document names.
    /// Another tenant's ask names another run, so it changes nothing.
    fn cancel(&self, tenant: &str, body: &[u8]) -> Answer {
        let task = lgwks_std::json::from_slice(body)
            .map_err(BodyFault::NotJson)
            .and_then(|document| task_of(&document));
        let task = match task {
            Ok(bytes) => keyed(&bytes),
            Err(fault) => Err(Answer::refused(400, "bad_request", &fault.to_string())),
        };
        let task = match task {
            Ok(task) => task,
            Err(refused) => return refused,
        };
        match withdraw_keyed(&self.shelves, self.named(tenant), &task) {
            Ok(Some(task_id)) => Answer::json(200, &json!({ "withdrawn": task_id })),
            Ok(None) => Answer::refused(404, "not_running", "no run of that task is running"),
            Err(cause) => host_fault("cancel", tenant, &cause),
        }
    }
}

impl Provider for Door {
    fn dispatch(&self, _: &str, _: &Effect) -> Option<Vec<u8>> {
        None
    }

    fn command(
        &self,
        tenant: &str,
        principal: Option<&Principal>,
        framed: &[u8],
    ) -> Option<Vec<u8>> {
        let (ask, body) = Ask::unframing(framed)?;
        // The edge admits a key for the path's tenant; anything else is not that tenant
        // asking (CWE-639).
        let answer = if principal.map(Principal::as_str) == Some(tenant) {
            match ask {
                Ask::Submit => self.submit(tenant, body),
                Ask::List => receipts::list(&self.named(tenant), &self.shelves, tenant, body),
                Ask::Read => receipts::read(&self.named(tenant), &self.shelves, tenant, body),
                Ask::Board | Ask::Continue => match named_tenant(tenant) {
                    Ok(typed) if ask == Ask::Board => {
                        self.workspace.board(&typed, &self.named(tenant))
                    }
                    Ok(typed) => self
                        .workspace
                        .continue_work(&typed, &self.named(tenant), body),
                    Err(cause) => Answer::refused(500, "host_fault", &cause.to_string()),
                },
                Ask::Cancel => self.cancel(tenant, body),
            }
        } else {
            Answer::refused(401, "unauthorized", "name yourself")
        };
        self.observed.served_pool(tenant, ask.route());
        Some(answer.framed())
    }
}

#[cfg(test)]
#[path = "sim_submit.rs"]
mod sim;

/// The receipt asks of this door, driven through it (larry#836).
#[cfg(all(test, unix))]
#[path = "sim_receipts.rs"]
mod receipt_sim;
