//! Why `larry exec` failed: the one error type of the executor, its message and its source
//! chain. Its own module because the executor's run and this type are two jobs (larry#398).

use std::path::PathBuf;

use crate::runtime::error::RuntimeError;
use lgwks_macros::Error;

use super::{
    AuthorFault, ConfineError, FloorError, LimitError, ReceiptError, RestoreError, SessionError,
    SessionStoreError, TaskError,
};
use crate::model::{ModelError, RouteError};

/// Why `larry exec` failed; each variant keeps its cause.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ExecError {
    /// Standard input could not be read.
    #[error("exec stdin unreadable: {0}")]
    Input(#[source] std::io::Error),
    /// The task document was refused.
    #[error("exec task: {0}")]
    Task(#[source] TaskError),
    /// Standard output could not be written.
    #[error("exec output unwritable: {0}")]
    Output(#[source] std::io::Error),
    /// `LARRY_STATE_DIR` is unset or empty.
    #[error("exec LARRY_STATE_DIR is unset or empty")]
    StateDirUnset,
    /// `PATH` is unset: no command is looked up under an empty path (larry#213).
    #[error("exec PATH is unset; set it to the directories the commands are found in")]
    PathUnset,
    /// `LARRY_POLICY` is required when an operator provisions a remote tenant.
    #[error("exec LARRY_POLICY is unset; set it before provisioning a tenant")]
    PolicyUnset,
    /// `LARRY_EXEC_TIMEOUT_MS` is not a whole number of milliseconds in 1..=86400000.
    #[error("exec LARRY_EXEC_TIMEOUT_MS is not a timeout in 1..=86400000: {value}")]
    BadTimeout {
        /// The value that was refused.
        value: String,
    },
    /// A tenant ceiling setting (`LARRY_EXEC_MAX_*`, `LARRY_EXEC_SHELLS`, `LARRY_EXEC_BASES`)
    /// is not the form it must take, so no default stands in for it (larry#439).
    #[error("exec {name} must be {expected}: {value}")]
    BadCeiling {
        /// The variable.
        name: &'static str,
        /// The form it must take.
        expected: &'static str,
        /// The value that was refused.
        value: String,
    },
    /// The task names a shell, base, timeout or deadline past this tenant's ceiling, so
    /// nothing was cloned and nothing ran (larry#439).
    #[error("exec task {what} {value} is past this tenant's ceiling {ceiling}; nothing ran")]
    PastCeiling {
        /// What the task named: `shell`, `base`, `timeout_ms` or `deadline_ms`.
        what: &'static str,
        /// The value it named.
        value: String,
        /// The ceiling it passed.
        ceiling: String,
    },
    /// The task ran past its whole-task deadline: the command running then was killed with
    /// its group and no command after it started (larry#439).
    #[error("exec task passed its deadline of {deadline_ms} ms; the running group was killed")]
    DeadlinePassed {
        /// The deadline, in milliseconds.
        deadline_ms: u64,
    },
    /// The tenant's kept reports are at its row or byte quota, so this keyed task
    /// claimed no row and nothing ran (larry#781).
    #[error(
        "exec this tenant's kept reports are at {name}={limit}, so nothing ran: raise it \
         with `larry limits {name}=N` or let report_days expire older ones"
    )]
    ReportQuota {
        /// The quota entry that is full: `report_rows` or `report_mib`.
        name: &'static str,
        /// Its value.
        limit: u64,
    },
    /// A command limit was refused: a `larry limits` word or a stored row outside its
    /// bounds. Nothing was written and nothing ran (larry#499).
    #[error("exec {0}")]
    Limit(#[source] LimitError),
    /// `LARRY_EXEC_OPEN` is set to something other than `1`, so it decides nothing
    /// (larry#498).
    #[error("exec LARRY_EXEC_OPEN must be unset or exactly 1: {value}")]
    BadOpen {
        /// The value that was refused.
        value: String,
    },
    /// `LARRY_EXEC_OPEN=1` where no command runs, confined or not (larry#962).
    #[error(
        "exec LARRY_EXEC_OPEN=1 is refused on {platform}: no command runs there, confined or not; unset it"
    )]
    OpenRefused {
        /// The platform.
        platform: &'static str,
    },
    /// `LARRY_POLICY` names a scope the executor does not know.
    #[error("exec LARRY_POLICY is not a scope name: {value}")]
    BadPolicy {
        /// The name that was refused.
        value: String,
    },
    /// `LARRY_FENCE_CONTROL` is not one typed host action.
    #[error("exec LARRY_FENCE_CONTROL is invalid: {value}: {cause}")]
    BadFenceControl {
        /// The refused control value.
        value: String,
        /// The parser's typed cause.
        cause: String,
    },
    /// The sqlite ledger could not be opened or migrated.
    #[error("exec ledger: {0}")]
    Ledger(#[source] lgwks_deps::sqlite::SqliteError),
    /// The state directory could not be made.
    #[error("exec state directory: {0}")]
    StateDir(#[source] std::io::Error),
    /// A ledger statement failed.
    #[error("exec ledger statement: {0}")]
    Sql(#[source] lgwks_deps::storefront::rusqlite::Error),
    /// A process group could not be signalled, probed or reaped.
    #[error("exec process group: {0}")]
    Reap(#[source] std::io::Error),
    /// An acceptance command could not be started, waited on or read.
    #[error("exec could not run {argv0}: {source}")]
    Spawn {
        /// The program that failed.
        argv0: String,
        /// The cause.
        source: std::io::Error,
    },
    /// A git step in the workspace failed.
    #[error("exec git {step} failed: {detail}")]
    Git {
        /// The git step that failed.
        step: &'static str,
        /// Git's stderr, trimmed.
        detail: String,
    },
    /// The repository path could not be canonicalized before authorization.
    #[error("exec repository path could not be read {}: {cause}", repo.display())]
    RepoPath {
        /// The repository path that was refused.
        repo: PathBuf,
        /// The filesystem refusal.
        #[source]
        cause: std::io::Error,
    },
    /// The repository is inside the executor's state directory.
    #[error("exec repository is inside the state directory: {}", repo.display())]
    RepoInsideState {
        /// The canonical repository path.
        repo: PathBuf,
    },
    /// The repository is not below one of this tenant's durable roots. A remote
    /// door denies when the tenant holds no root row; a local door denies once
    /// its first root row binds it. Provision a root to allow it.
    #[error("exec repository is not in the tenant allowlist: {}; run `larry serve provision <root>` to allow it", repo.display())]
    RepoNotAllowed {
        /// The canonical repository path.
        repo: PathBuf,
    },
    /// A configured repository root could not be canonicalized.
    #[error("exec repository root could not be read {}: {cause}", repo.display())]
    RepoRoot {
        /// The root path that was refused.
        repo: PathBuf,
        /// The filesystem refusal.
        #[source]
        cause: std::io::Error,
    },
    /// A repository root was not absolute.
    #[error("exec repository root is not absolute: {repo}")]
    RelativeRepoRoot {
        /// The root path that was refused.
        repo: String,
    },
    /// A configured repository root is already at the per-tenant bound.
    #[error("exec tenant repository allowlist is full ({limit} roots)")]
    RepoRootLimit {
        /// The maximum roots per tenant.
        limit: usize,
    },
    /// A proof floor, set or stored, is outside its bounds (larry#711).
    #[error("exec {0}")]
    Floor(#[source] FloorError),
    /// The tenant already holds as many proof floors as one may (larry#711).
    #[error("exec tenant proof floors are full ({limit} roots)")]
    FloorLimit {
        /// The maximum floors per tenant.
        limit: usize,
    },
    /// The repository could not be cloned.
    #[error("exec could not clone {}", repo.display())]
    NotARepo {
        /// The repository path that was refused.
        repo: PathBuf,
    },
    /// The base commit-ish could not be checked out.
    #[error("exec could not check out base {base}")]
    BadBase {
        /// The base that was refused.
        base: String,
    },
    /// A process group outlived its leader and did not clear.
    #[error("exec process group {pgid} survived its kill")]
    GroupSurvived {
        /// The surviving process group.
        pgid: i32,
    },
    /// The workspace directory could not be created, read or removed.
    #[error("exec workspace: {0}")]
    Workspace(#[source] std::io::Error),
    /// A child or group could not be ended after an earlier refusal. The earlier refusal
    /// stays the source, so the operator sees both causes and neither is flattened into a
    /// string (larry#343).
    #[error("{cause}; {step}: {fault}")]
    Cleanup {
        /// The refusal the cleanup ran after.
        #[source]
        cause: Box<ExecError>,
        /// The cleanup step that failed, as the operator reads it.
        step: &'static str,
        /// Why that step failed.
        fault: Box<ExecError>,
    },
    /// The store holding the receipt key could not be created or made owner-only.
    #[error("exec receipt key store: {0}")]
    KeyStore(#[source] std::io::Error),
    /// Another file's bytes were copied over the store while its write-ahead log was live, so
    /// the log would bring back keys the copy does not hold (larry#1052). Nothing is served.
    #[error(
        "{} was written over in place while its write-ahead log was live, so it is refused; \
         stop every larry process and run `larry restore <backup>`",
        store.display()
    )]
    StoreOverwritten {
        /// The store's file.
        store: PathBuf,
    },
    /// `larry restore` changed nothing.
    #[error("restore: {0}")]
    Restore(#[source] RestoreError),
    /// The OS refused entropy for a new receipt key; there is no weaker fallback.
    #[error("exec receipt key entropy: {0}")]
    Entropy(#[source] lgwks_std::random::EntropyError),
    /// A run id could not be minted: the wall clock or the OS entropy refused, and
    /// no value is substituted for it (larry#182 defect 3).
    #[error("exec run id: {0}")]
    Id(#[source] lgwks_std::id::V7Error),
    /// The receipt key row is missing right after its insert.
    #[error("exec receipt key row is missing after its insert")]
    KeyMissing,
    /// No receipt key is stored for this tenant: no run sealed one yet, and a
    /// read-only lookup never mints one (larry#211).
    #[error("exec receipt key is missing for this tenant; seal a run or rotate one in first")]
    NoReceiptKey,
    /// The receipt store itself is absent: `larry key` and `larry verify` on an
    /// empty state directory create nothing and mint nothing (larry#211).
    #[error("exec state store is missing; run a task in LARRY_STATE_DIR first")]
    NoStore,
    /// A session checkpoint's stored state does not read back as JSON (larry#886).
    #[error("exec checkpoint of task {task_id} is damaged: {cause}")]
    CheckpointDamaged {
        /// The task whose row does not read back.
        task_id: String,
        /// The JSON refusal.
        #[source]
        cause: lgwks_std::json::Error,
    },
    /// The stored tenant id is not 32 hex characters.
    #[error("exec stored tenant id is not 32 hex characters: {0}")]
    BadTenantId(#[source] lgwks_std::hex::DecodeError),
    /// `LARRY_TENANT` names a tenant the edge would refuse (larry#211).
    #[error(
        "exec LARRY_TENANT is not a tenant name (1 to 64 ascii letters, digits, _ or -): {value}"
    )]
    BadTenant {
        /// The name that was refused.
        value: String,
    },
    /// `LARRY_TENANT` spells the nil or max UUID, which names nobody
    /// (larry#480).
    #[error("exec LARRY_TENANT is refused: {cause}")]
    ReservedTenant {
        /// Which reserved value it spelt.
        #[source]
        cause: crate::contracts::error::IdError,
    },
    /// A stored or derived identifier is the nil or max UUID (larry#480).
    #[error("exec identifier refused: {0}")]
    Identifier(#[source] crate::contracts::error::IdError),
    /// A clock reading does not fit the store's integer: fail closed, never
    /// wrapped or saturated (larry#211).
    #[error("exec integer out of range: {0}")]
    Range(#[from] std::num::TryFromIntError),
    /// The stored receipt key seed is not 32 bytes.
    #[error("exec receipt key seed is not 32 bytes: {0}")]
    KeySeedLength(#[source] std::array::TryFromSliceError),
    /// A receipt was refused.
    #[error("verify: {0}")]
    Receipt(#[source] ReceiptError),
    /// A `LARRY_MODEL_*` setting is unusable, or the variable a route names for
    /// its key is unset.
    #[error("exec model config: {0}")]
    ModelConfig(#[source] ModelError),
    /// A session's model call failed, so its effect is journaled failed (larry#771).
    #[error("exec model call: {0}")]
    Call(#[source] ModelError),
    /// The route a task's model calls would use is unknown, absent or damaged
    /// (larry#201): nothing was sent.
    #[error("exec: {0}")]
    Route(#[source] RouteError),
    /// The model step could not write one of the brief's files; nothing was sealed.
    #[error("exec could not write {path}: {fault}")]
    Author {
        /// The repo-relative path being written.
        path: String,
        /// Why it could not be written.
        #[source]
        fault: AuthorFault,
    },
    /// The run's owner cancelled it: a running command's group is killed and
    /// nothing is sealed (larry#506).
    #[error("exec: the task was cancelled, so nothing was sealed")]
    Cancelled,
    /// The run was withdrawn from outside while its clone was made. The gate seals it as the
    /// rejected report every withdrawal gets, so no caller of the executor sees it (larry#963).
    #[error("exec: the task was withdrawn while its clone was made")]
    Withdrawn,
    /// A retry of an idempotency key whose first run is still running: nothing ran a
    /// second time, and the same retry later reads that run's report (larry#834).
    #[error(
        "exec the run of this idempotency_key is still running, so nothing ran; retry it later"
    )]
    StillRunning,
    /// The admission gate refused to run the task.
    #[error("exec gate: {0}")]
    Gate(#[from] RuntimeError),
    /// The policy lacks a scope a door that runs no task needs (larry#589):
    /// nothing was read or sent.
    #[error("gate: policy_refuses: {scope}")]
    PolicyRefuses {
        /// The scope's name as `LARRY_POLICY` writes it.
        scope: String,
    },
    /// `larry model` on a platform where Larry asks no model yet (larry#962): nothing was sent.
    #[error("Larry asks no model on {platform} yet, so nothing was sent")]
    ModelRefused {
        /// The platform.
        platform: &'static str,
    },
    /// A brief holds a key or a token. It is sent as it stands, so nothing was
    /// sent (larry#589).
    #[error("exec: {part} holds a key or token, so the brief was not sent")]
    BriefSecret {
        /// The goal, or the repo-relative path of the file.
        part: String,
    },
    /// The task body ran and its report was sealed, but the runtime could not
    /// make the run's record durable, so the sealed report is not returned
    /// (larry#182). A sealed report is only a receipt for work whose record
    /// landed, and a tick that failed its sync proves the record did not.
    #[error("exec run finished but its record is not durable, so no report is returned: {0}")]
    Unsealed(#[source] RuntimeError),
    /// The task journals directory could not be created, listed or tidied (larry#75).
    #[error("exec journals: {0}")]
    Journals(#[source] std::io::Error),
    /// A task journal's lock could not be probed, so the run's liveness is unknown and
    /// is never reported as dead (larry#334).
    #[error("exec journal: {0}")]
    Journal(#[source] RuntimeError),
    /// The host's journal key could not be used, so no run journal is read or
    /// written (larry#487) and no receipt key is derived (larry#501).
    #[error("exec journal key (LARRY_JOURNAL_KEY_FILE): {0}")]
    JournalKey(#[from] super::KeyFault),
    /// A receipt key row this host's key did not write: the state was copied
    /// from another host, or the row was changed or moved (larry#501).
    #[error(
        "receipt key {key_id} was not made under this host's key (LARRY_JOURNAL_KEY_FILE): \
         bring the key file that made it, or run `larry key rotate`"
    )]
    ForeignReceiptKey {
        /// The id of the refused row.
        key_id: i64,
    },
    /// A terminal session was refused before anything ran (larry#93).
    #[error("session: {0}")]
    Session(#[source] SessionError),
    /// A TUI session row was refused: unknown id, bad name, full store or
    /// damaged bytes, never a silent loss (larry#256).
    #[error("tui session: {0}")]
    TuiSession(#[from] SessionStoreError),
    /// A variable Larry reads holds bytes that are not UTF-8: it is refused,
    /// never read as unset (larry#239).
    #[error("exec {name} is not UTF-8; set it to UTF-8 text")]
    NotUnicode {
        /// The variable's name.
        name: String,
    },
    /// The environment holds this variable twice, in two spellings the system takes as one
    /// (larry#962).
    #[error("exec {name} is set twice, in two letter cases this system takes as one; unset one")]
    SameVariable {
        /// The second spelling met.
        name: String,
    },
    /// A session's commands could not be confined to a workspace copy, so none ran
    /// (larry#243).
    #[error("exec confinement: {0}")]
    Confine(#[source] ConfineError),
    /// A program the executor was asked for on a platform where it starts none (larry#962).
    #[error("exec did not start {program} in {}: Larry runs no command on {platform} yet", directory.display())]
    NotStarted {
        /// The program.
        program: String,
        /// Where it would have run.
        directory: std::path::PathBuf,
        /// The platform.
        platform: &'static str,
    },
    /// The folder is past a bound a workspace copy keeps, so no copy was made (larry#243).
    #[error("the folder is too large to copy for an isolated session: more than {limit} {what}")]
    SnapshotTooLarge {
        /// What was counted: files, bytes, directory levels or bytes of file names.
        what: &'static str,
        /// The bound it passed.
        limit: u64,
    },
}

impl ExecError {
    /// A cleanup that failed after `cause`, which stays the source (larry#343).
    pub(crate) fn cleanup(cause: Self, step: &'static str, fault: Self) -> Self {
        Self::Cleanup {
            cause: Box::new(cause),
            step,
            fault: Box::new(fault),
        }
    }
}
