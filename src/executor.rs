//! The executor behind `larry exec` (larry#85), its signed receipts (larry#86)
//! and the model step that writes a brief's files before acceptance (larry#123).

mod author;
mod body;
mod canon;
mod ceiling;
#[cfg(unix)]
mod cgroup;
#[cfg(unix)]
mod clones;
pub mod code;
mod command;
mod compact;
mod confine;
mod container;
pub(crate) mod dotgit;
mod edit;
mod error;
pub(super) mod fence_control;
mod finish;
mod gate;
mod identity;
mod init;
mod island;
mod journal_key;
mod keys;
mod ledger;
pub(crate) mod mcp_probe;
pub mod mcp_servers;
mod outputs;
mod patch;
mod prepared;
mod proof;
mod proof_run;
mod receipt;
mod recovery;
mod redact;
mod repo_identity;
mod rlimit;
mod route_select;
pub mod routes;
#[cfg(unix)]
mod run;
#[cfg(any(windows, test))]
mod run_windows;
mod seal;
mod search;
mod search_walk;
mod session;
mod session_turn;
#[cfg(all(test, unix))]
mod sim_destination;
#[cfg(test)]
mod sim_env;
#[cfg(all(test, unix))]
pub(crate) mod sim_gateway;
#[cfg(all(test, unix))]
mod sim_repo_identity;
#[cfg(test)]
mod sim_secondary;
#[cfg(test)]
pub(crate) mod sim_tree;
mod skills;
mod system_tool;
mod task;
mod watch;
mod workspace;
pub(crate) mod workspace_view;

// A command needs a group that dies with it. Windows starts none yet and says so; a target that is
// neither has no answer at all, so the build refuses (larry#962).
#[cfg(not(any(unix, windows)))]
compile_error!("the executor builds for Unix, and for Windows, where it starts no command");

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::contracts::authority::Scope;
use crate::contracts::ids::TenantId;
use body::{TaskRun, finish_task, prepare_task};
pub(crate) use command::{Place, StreamCallback};
pub use ledger::checkpoints::{task_checkpoint, task_checkpoints};
pub(crate) use ledger::epochs::{Epoch, Stamp, probe, stamps};
pub use ledger::limits::command_limits;
use ledger::reports::Claim;
pub(crate) use ledger::reports::Kept;
pub(crate) use ledger::restore::hold_store;
pub use ledger::restore::{RestoreError, restore_store};
pub(crate) use ledger::runs::withdraw_keyed;
pub use ledger::runs::{running_tasks, withdraw_task};
pub(crate) use ledger::sessions::NewSession;
pub use ledger::sessions::SessionStoreError;
pub(crate) use ledger::{Ledger, Shelves, private_tree};
pub use proof::{Floor, FloorError, floor_of, set_floor};
pub use rlimit::LimitError;
pub(crate) use run::{RunHooks, run_command};
#[cfg(windows)]
use run_windows as run;
use workspace::sweep;

use crate::faults::{Event as FaultEvent, Faults};
use crate::model::{ModelConfig, Route, is_proxy_variable};
pub use author::AuthorFault;
pub use confine::ConfineError;
pub(crate) use confine::Platform;
pub(crate) use container::{ContainerProof, container_proof};
pub use error::ExecError;
pub use gate::admit_egress;
pub(crate) use identity::{admit_name, named_tenant};
pub(crate) use init::run_init;
pub(crate) use island::Isolation;
use journal_key::HostKey;
pub use journal_key::KeyFault;
pub use keys::{
    provision_tenant, rotate_receipt_key, state_public_key, trusted_key, verify_state_report,
};
pub(crate) use keys::{state_ledger, tenant_store};
pub(crate) use prepared::{Prepared, prepare};
pub(crate) use receipt::Seal;
pub use receipt::{MAX_REPORT_BYTES, ReceiptError, Verdict, verify};
pub use session::SessionError;
pub(crate) use session::{Approval, Handoff, MAX_INSTRUCTION_BYTES, Observer, Stop, run_session};
pub(crate) use skills::skills_command;
pub(crate) use task::Knobs;
pub use task::{Task, TaskError};
pub(crate) use watch::Watch;

/// The denial a task asking for model commands receives until Nova isolation
/// lands (logicalworks-crates#846): nothing runs, and the signed report says so.
const MODEL_COMMANDS_DENIED: &str =
    "model_commands: isolation unavailable until Nova lands (logicalworks-crates#846)";

/// Largest accepted command timeout, in milliseconds (one day).
pub(crate) const MAX_TIMEOUT_MS: u64 = 86_400_000;

/// The variables that name the person's home, the first one set first: `USERPROFILE` is Windows's.
const HOME_VARIABLES: [&str; 2] = ["HOME", "USERPROFILE"];

/// Whether Larry reads the variable `name`: `PATH`, the home's two, every `LARRY_` one and
/// the proxy variables a model call would obey (larry#602).
fn read_by_larry(name: &str) -> bool {
    name == "PATH"
        || HOME_VARIABLES.contains(&name)
        || name.starts_with("LARRY_")
        || is_proxy_variable(name)
}

/// The person's home, as every part of Larry reads it: the first of [`HOME_VARIABLES`] that is
/// set and not empty (larry#962).
pub(crate) fn home_of(read: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    HOME_VARIABLES
        .into_iter()
        .find_map(|name| read(name).filter(|value| !value.is_empty()))
}

/// `name` as `platform` looks it up: Windows takes `Path` and `PATH` as one name.
fn folded(platform: Platform, name: &str) -> String {
    match platform {
        Platform::Windows => name.to_ascii_uppercase(),
        Platform::Macos | Platform::Linux | Platform::Other => name.to_owned(),
    }
}

/// The process environment as one snapshot every setting reads from: a
/// variable that is absent is unset, and a variable Larry reads whose name or
/// value is not UTF-8 refuses the whole snapshot, so no setting falls back to
/// a default on bytes it could not read.
///
/// # Errors
///
/// [`ExecError::NotUnicode`] naming the first such variable, and [`ExecError::SameVariable`] where
/// the system takes two of them as one.
pub fn process_env() -> Result<impl Fn(&str) -> Option<String> + Send + Sync + 'static, ExecError> {
    let platform = Platform::host();
    Ok(reader(platform, snapshot(platform, std::env::vars_os())?))
}

/// Reads one variable of `table`, a [`snapshot`] of `platform`'s, by any name it takes for it.
fn reader(
    platform: Platform,
    table: BTreeMap<String, String>,
) -> impl Fn(&str) -> Option<String> + Send + Sync + 'static {
    move |name: &str| table.get(&folded(platform, name)).cloned()
}

/// The variables Larry reads out of `vars`, as text: the one place a byte string from the
/// environment becomes a setting. A refusal names the variable, never its value. Two names
/// `platform` takes as one are refused, because which of them it would answer is a guess.
fn snapshot(
    platform: Platform,
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<BTreeMap<String, String>, ExecError> {
    let mut table = BTreeMap::new();
    for (name, value) in vars {
        let lossy = name.to_string_lossy().into_owned();
        if !read_by_larry(&folded(platform, &lossy)) {
            continue;
        }
        match (name.into_string(), value.into_string()) {
            (Ok(name), Ok(value)) => {
                let twice = table.insert(folded(platform, &name), value).is_some();
                if twice && platform == Platform::Windows {
                    return Err(ExecError::SameVariable { name });
                }
            }
            (Ok(_) | Err(_), Err(_)) | (Err(_), Ok(_)) => {
                return Err(ExecError::NotUnicode { name: lossy });
            }
        }
    }
    Ok(table)
}

/// The non-empty `LARRY_STATE_DIR` that `read` yields.
fn state_dir(read: &impl Fn(&str) -> Option<String>) -> Result<PathBuf, ExecError> {
    read("LARRY_STATE_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or(ExecError::StateDirUnset)
}

/// One sealed run report and the verdict its receipt carries.
#[derive(Debug)]
#[non_exhaustive]
pub struct Report {
    /// The report with its `accepted` verdict and `receipt`.
    json: lgwks_std::json::Value,
    /// Whether the run was accepted.
    accepted: bool,
    /// The sealed report exactly as it was printed, so a retry answers with the
    /// bytes the ledger recorded rather than a re-rendering of them.
    bytes: Vec<u8>,
}

impl Report {
    /// The sealed report, as printed.
    #[must_use]
    pub const fn json(&self) -> &lgwks_std::json::Value {
        &self.json
    }

    /// The sealed report's exact bytes, the value the ledger keeps.
    #[must_use]
    pub(crate) fn bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    /// Whether the run was accepted: no denial, a diff, every command passed.
    #[must_use]
    pub const fn accepted(&self) -> bool {
        self.accepted
    }

    /// Whether this report carries a seal at all: one the gate could not make
    /// durable is never a record a retry may answer from (larry#182).
    #[must_use]
    pub(crate) fn carries_a_seal(&self) -> bool {
        self.json.get(receipt::RECEIPT).is_some()
    }

    /// Seals a report body under `key` as key id `key_id`.
    fn sealed(
        body: lgwks_std::json::Value,
        key: &lgwks_std::sign::SecretKey,
        key_id: i64,
    ) -> Report {
        let (json, accepted) = receipt::seal(body, key, key_id);
        let bytes = json.to_string().into_bytes();
        Report {
            json,
            accepted,
            bytes,
        }
    }

    /// The report a ledger recorded, re-derived rather than trusted: its seal is
    /// checked under `key`, the tenant's key of the id the report names, and its
    /// verdict re-derived, so a retry never answers with a record this tenant did
    /// not seal (larry#182 defect 3), and a rotation strands none (larry#501).
    ///
    /// # Errors
    ///
    /// [`ExecError::Receipt`] when the recorded bytes are not a report `key`
    /// sealed.
    pub(crate) fn parse(
        bytes: &[u8],
        key: &lgwks_std::sign::PublicKey,
    ) -> Result<Report, ExecError> {
        let verdict = receipt::verify(bytes, key).map_err(ExecError::Receipt)?;
        let json = lgwks_std::json::from_slice(bytes)
            .map_err(|cause| ExecError::Receipt(ReceiptError::Malformed(cause)))?;
        Ok(Report {
            json,
            accepted: verdict.accepted(),
            bytes: bytes.to_vec(),
        })
    }
}

/// Reads one environment variable: the process environment in the binary, a
/// table in a test. A route's key is read through it when a task reaches the
/// model, not before, so a key rotated between two tasks is the next task's.
type EnvReader = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Settings the executor reads from its environment.
#[derive(Clone)]
#[non_exhaustive]
pub struct Settings {
    /// Directory holding the ledger and the workspaces.
    state_dir: PathBuf,
    /// The tenant this run executes as: `LARRY_TENANT` when it names one, else
    /// the store's default (larry#211).
    tenant: TenantId,
    /// The hex text every ledger row of this tenant carries.
    tenant_text: String,
    /// Longest an acceptance command may run before its group is killed, when its task
    /// names no timeout of its own.
    timeout: Duration,
    /// What this tenant lets a task name: its shell, base, timeout and deadline (larry#439).
    ceilings: ceiling::Ceilings,
    /// The PATH the acceptance commands and git run under.
    path: String,
    /// The scopes the gate authorizes tasks against. Local settings read
    /// `LARRY_POLICY`; remote settings read the tenant ledger.
    policy: BTreeSet<Scope>,
    /// Whether this door is local (`larry exec`, bare `larry`): with no
    /// provisioned root row it allows any absolute path outside the state
    /// directory, while a remote door denies. Set once in `from_env_mode`.
    local: bool,
    /// Whether the operator set `LARRY_EXEC_OPEN=1` on a local door, so a task with no brief
    /// runs its commands unconfined (larry#498).
    open: bool,
    /// The person's home, which no confined command's read root may be or hold.
    home: Option<String>,
    /// Where a task's route reads its key and the `LARRY_MODEL_*` knobs from.
    read: EnvReader,
    /// The host key run journals are tagged under, read at its first use (larry#487).
    host: Arc<OnceLock<HostKey>>,
    /// The store connections every ledger of these settings leases, shared by every clone
    /// and, under `larry serve`, by every request (larry#910).
    shelves: Shelves,
    /// Whether this host has swept workspaces and recovered journals: once, at its first start,
    /// shared by every clone (larry#500).
    swept: Arc<Mutex<bool>>,
    /// The model budget every door of this state directory spends from (larry#672).
    limiter: Arc<crate::model::Limiter>,
    /// Optional host authority action for the next admitted task.
    pub(crate) fence_control: Option<fence_control::FenceControl>,
    /// Where this state directory's secondary faults go (larry#515).
    faults: Faults,
    /// The journal capacity a simulation gives a run, to make its record fail.
    #[cfg(test)]
    journal_capacity: Option<usize>,
}

impl fmt::Debug for Settings {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Settings")
            .field("state_dir", &self.state_dir)
            .field("timeout", &self.timeout)
            .field("ceilings", &self.ceilings)
            .field("path", &self.path)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl Settings {
    /// Reads the settings through `read`, which yields one variable or `None`.
    /// The model is not read here: a task's route is resolved, and its key and
    /// `LARRY_MODEL_*` knobs are read, only when the task reaches a model.
    pub fn from_env(
        read: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Result<Settings, ExecError> {
        Self::from_env_mode(read, true, Shelves::default())
    }

    /// Reads executor settings for a remote door. Remote policy never falls back
    /// to `LARRY_POLICY`, and a missing ledger row is deny-all.
    pub(crate) fn remote_from_env(
        read: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Result<Settings, ExecError> {
        Self::from_env_mode(read, false, Shelves::default())
    }

    /// [`Settings::remote_from_env`] whose ledgers lease from `shelves`, which the
    /// caller keeps across requests: `larry serve`'s door holds one for the process,
    /// so a request opens no store connection another one already opened (larry#910).
    pub(crate) fn remote_shelved(
        read: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
        shelves: Shelves,
    ) -> Result<Settings, ExecError> {
        Self::from_env_mode(read, false, shelves)
    }

    /// Reads the common settings and selects the policy owner for the door.
    /// The tenant is selected first, so the remote policy read names the same
    /// tenant the run executes as (larry#211).
    fn from_env_mode(
        read: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
        local: bool,
        shelves: Shelves,
    ) -> Result<Settings, ExecError> {
        let state_dir = state_dir(&read)?;
        let (ceilings, timeout) = ceiling::Ceilings::from_env(&read)?;
        let path = read("PATH").ok_or(ExecError::PathUnset)?;
        // A remote door has no operator beside it, so it never reads the opt-out. A refused one
        // opens no store.
        let open = local && confine::opted_out(Platform::host(), &read)?;
        let (store, tenant, tenant_text) =
            Ledger::open_selected_on(Some(&shelves), &state_dir, &read)?;
        // One spelling for every downstream path: a relative or symlinked state
        // directory canonicalizes here, once, so workspaces, journals and git
        // never see two spellings of one directory (larry#211).
        let state_dir = std::fs::canonicalize(&state_dir).map_err(ExecError::StateDir)?;
        let policy = if local {
            gate::policy(&read)?
        } else {
            store.tenant_policy(&tenant_text)?
        };
        let fence_control = fence_control::read(&read)?;
        let home = home_of(&read);
        Ok(Settings {
            open,
            home,
            faults: Faults::operator(Some(&state_dir)),
            #[cfg(test)]
            journal_capacity: None,
            state_dir,
            tenant,
            tenant_text,
            timeout,
            ceilings,
            path,
            policy,
            local,
            read: Arc::new(read),
            host: Arc::default(),
            shelves,
            swept: Arc::default(),
            limiter: crate::model::Limiter::over(Box::new(std::sync::Mutex::new(store))),
            fence_control,
        })
    }

    /// The host key every run journal is tagged under, read or made once per
    /// settings.
    ///
    /// # Errors
    ///
    /// [`ExecError::JournalKey`] naming why the key file cannot be used.
    fn host_key(&self) -> Result<&HostKey, ExecError> {
        if let Some(key) = self.host.get() {
            return Ok(key);
        }
        let key = HostKey::from_env(&*self.read, &self.state_dir)?;
        Ok(self.host.get_or_init(|| key))
    }

    /// The store under the state directory, leased from these settings' shelves
    /// (larry#910).
    ///
    /// # Errors
    ///
    /// The errors of [`Ledger::open_on`].
    pub(crate) fn ledger(&self) -> Result<Ledger, ExecError> {
        Ledger::open_on(Some((&self.shelves, &self.faults)), &self.state_dir)
    }

    /// Whether this door is local: remote doors deny a tenant with no root row.
    pub(crate) const fn is_local(&self) -> bool {
        self.local
    }

    /// The directory holding the ledger and the workspaces.
    pub(crate) fn state_dir(&self) -> &std::path::Path {
        self.state_dir.as_path()
    }

    /// The channel of this state directory's secondary faults.
    pub(crate) fn faults(&self) -> &Faults {
        &self.faults
    }

    /// These settings with the secondary faults of their state directory claimed by `sink`,
    /// which answers whether it took the event.
    pub(crate) fn hosted_by(
        mut self,
        sink: impl Fn(&FaultEvent) -> bool + Send + Sync + 'static,
    ) -> Settings {
        self.faults = self.faults.hosted_by(sink);
        self
    }

    /// The tenant this run executes as.
    pub(crate) fn tenant(&self) -> TenantId {
        self.tenant
    }

    /// The hex text every ledger row of this tenant carries.
    pub(crate) fn tenant_text(&self) -> &str {
        self.tenant_text.as_str()
    }

    /// Refreshes the remote door's policy from the durable tenant ledger. The process may
    /// stay open while an operator provisions or withdraws a tenant, so a cached snapshot
    /// must not outlive the prompt that uses it.
    pub(crate) fn refresh_remote_policy(&mut self) -> Result<(), ExecError> {
        self.policy = self.ledger()?.tenant_policy(&self.tenant_text)?;
        Ok(())
    }

    /// The route a task naming `named` (or none) sends its model calls to: the
    /// named route, else the tenant's default, else the environment's, else a
    /// refusal. Nothing is sent to resolve it.
    pub(crate) fn route(&self, ledger: &Ledger, named: Option<&str>) -> Result<Route, ExecError> {
        routes::resolve_for(ledger, &self.state_dir, named, &|name: &str| {
            (self.read)(name)
        })
    }

    /// Makes `dir`, whose files are written, a one-commit repository: the test fixtures' origin.
    #[cfg(all(test, unix))]
    pub(crate) fn seed_origin(&self, dir: &std::path::Path) -> Result<(), ExecError> {
        workspace::seed_origin(&self.state_dir, &self.path, dir)
    }

    /// The model configuration for calls over `route`: its key is read now, from
    /// the variable the route names. A remote door is refused a stored route that
    /// points inside this host's network before the key is read (larry#627), and its
    /// calls over a stored route judge every address they dial (larry#510).
    pub(crate) fn model_config(&self, route: &Route) -> Result<ModelConfig, ExecError> {
        let judged = !self.local && route.is_stored();
        if judged && let Some(refusal) = route.destination_refusal() {
            return Err(ExecError::Route(refusal));
        }
        ModelConfig::for_route(route, &|name: &str| (self.read)(name))
            .map(|config| config.public_only(judged))
            .map_err(ExecError::ModelConfig)
    }
}

/// Whether to retry a model refusal after `wait`. The executor never blocks on a
/// clock: a retry that needs no wait goes ahead (`LARRY_MODEL_BACKOFF_MS=0`), and
/// one that would wait stops, so the planner gets the typed refusal, with any
/// `Retry-After`, at once and decides whether to resubmit.
pub(super) const fn backoff(wait: Duration) -> bool {
    wait.is_zero()
}

/// Runs a task: clones its repository at the base, has the model write the brief's files
/// when the task carries one, runs each acceptance command in order, and returns the report
/// with the staged diff, sealed under the tenant's key. A task asking for model
/// commands is denied: nothing runs, and its sealed report is never accepted. Every other
/// task runs only after the admission gate authorized it (larry#164): its clone and model
/// step, each acceptance command and its proof commands are each one dispatched effect
/// (larry#768), and a policy refusal seals a report that ran nothing.
///
/// # Errors
///
/// The task is refused before or while it runs; see [`ExecError`].
pub fn execute(task: &Task, settings: &Settings) -> Result<Report, ExecError> {
    execute_watched(task, settings, Watch::unwatched())
}

/// [`execute`] for an owner that can cancel the run and hears each command finish
/// (larry#506). A cancelled run is [`ExecError::Cancelled`] with nothing sealed.
pub(crate) fn execute_watched(
    task: &Task,
    settings: &Settings,
    watch: Watch<'_>,
) -> Result<Report, ExecError> {
    watch.check()?;
    // The tenant's ceilings decide first: a shell, base, timeout or deadline past one is
    // refused before the ledger opens, so nothing is cloned and nothing runs (larry#439).
    let limits = settings.ceilings.limits(task, settings.timeout)?;
    let prepared = prepare(settings)?;
    let repository = prepared.ledger.authorized_repo(
        prepared.tenant_text.as_str(),
        &settings.state_dir,
        task.repo(),
        settings.is_local(),
    )?;
    execute_prepared(task, settings, limits, &prepared, &repository, watch)
}

/// Executes after the caller has supplied a repository authorized for this route.
fn execute_prepared(
    task: &Task,
    settings: &Settings,
    limits: ceiling::Limits,
    prepared: &Prepared,
    repository: &std::path::Path,
    watch: Watch<'_>,
) -> Result<Report, ExecError> {
    let (ledger, seal) = (&prepared.ledger, prepared.seal());
    let tenant = prepared.tenant_text.as_str();
    let task_id = identity::run_id(task, &prepared.tenant, |former| {
        Ok(ledger.holds_report(tenant, former)?
            || recovery::stands(ledger, &settings.state_dir, tenant, former)?)
    })?;
    let task_digest = digest_hex(task.bytes());
    // Every clock is made before the claim, so nothing between the claim and its
    // settlement returns early with the row still held.
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    // The one clock the deadline reads, anchored like every executor clock (larry#268).
    let deadline_clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    let gate_clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    // A task that names an idempotency key is the client's statement that a retry
    // of it is the same request, so a retry whose record the ledger already holds
    // is answered from that record and the body never runs a second time
    // (larry#182 defect 3). The claim also holds the row the report is kept in, so
    // a tenant at its quota is refused before anything runs (larry#781).
    let mut made = None;
    if task.idempotency_key().is_some() {
        match ledger.claim_report(
            tenant,
            &task_id,
            &task_digest,
            prepared.limits,
            clock.now(),
            MAX_REPORT_BYTES,
        )? {
            Claim::Kept(earlier) => return parsed_report(ledger, settings, tenant, &earlier),
            Claim::Open { made: this_run } => made = Some(this_run),
        }
    }
    let ran = if task.has_model_commands() {
        Ok(Report::sealed(
            lgwks_std::json::json!({
                "task_id": task_id,
                "task_digest": task_digest,
                "diff": null,
                "results": [],
                "denied": [MODEL_COMMANDS_DENIED],
            }),
            seal.key,
            seal.id,
        ))
    } else {
        let subject = gate::Subject {
            required: gate::required_scopes(task),
            path: repository,
            bytes: task.bytes(),
        };
        let run = TaskRun {
            task,
            repository,
            settings,
            task_id: &task_id,
            limits,
            prepared,
            watch,
        };
        let gate = gate::Gate {
            settings,
            task_id: &task_id,
            task_digest: &task_digest,
            tenant: prepared.tenant,
            seal,
            clock: gate_clock,
            // A person may withdraw this run from outside it while it holds its lock (larry#772).
            withdrawal: Some(ledger::runs::Withdrawal {
                ledger,
                state: &settings.state_dir,
                tenant,
                task_id: &task_id,
                repo: repository,
            }),
            record: made.map(|_| gate::Record {
                ledger,
                tenant,
                clock: &clock,
                settle_own: !prepared.swept_here,
            }),
        };
        gate::admit_then(
            subject,
            gate,
            || prepare_task(Platform::host(), run, &deadline_clock),
            |stage, commands| finish_task(run, stage, commands),
        )
    };
    match made {
        Some(made) => {
            ledger.settle_report((tenant, &task_id, &task_digest), made, ran, clock.now())
        }
        None => ran,
    }
}

/// The report `tenant`'s run `task_id` keeps, if it has one, checked under the key it names.
fn kept_report(
    ledger: &Ledger,
    settings: &Settings,
    tenant: &str,
    task_id: &str,
) -> Result<Option<Report>, ExecError> {
    ledger
        .report(tenant, task_id, MAX_REPORT_BYTES)?
        .map(|bytes| parsed_report(ledger, settings, tenant, &bytes))
        .transpose()
}

/// The kept report `bytes` are, re-derived under the tenant's key of the id they name.
fn parsed_report(
    ledger: &Ledger,
    settings: &Settings,
    tenant: &str,
    bytes: &[u8],
) -> Result<Report, ExecError> {
    let key = keys::named_key(ledger, settings.host_key()?, tenant, bytes)?;
    Report::parse(bytes, &key)
}

/// The BLAKE3 digest of `bytes`, as 64 hex characters.
fn digest_hex(bytes: &[u8]) -> String {
    let mut hasher = lgwks_std::hash::Hasher::new();
    hasher.update(bytes);
    hasher.finalize().to_hex()
}

/// Which repository a door may clone, and the tenant's root bound (larry#207).
#[cfg(all(test, unix))]
mod sim_repository_authority;
