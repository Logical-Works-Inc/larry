//! `GET|POST /t/{tenant}/workspace`: the tenant's work board and a Continue through the
//! shared coordinator (larry#484, ADR 0258).
//!
//! The edge admits the tenant's bearer key and hands each ask to a command on its own
//! pool, as the submit route does. The board is [`crate::executor::workspace_view`]'s
//! projection of the tenant's live task rows; a Continue is validated, bounded and
//! retained by [`crate::runtime::workspace::ContinueCoordinator`], the one route the
//! TUI's `/work` command shares. The owner boundary is
//! [`crate::contracts::workspace::MissingMooAdapter`]: no Moo owner is connected yet, so
//! every continue is answered `awaiting_dependency` and nothing is admitted — the truth,
//! never a fabricated queue.
//!
//! One view generation is rebuilt when the ledger's read changes and kept when it did
//! not, so a retry identity outlives asks that changed nothing; a changed generation is
//! a teardown, and durable identity across one belongs to the owner (ADR 0258). Only a
//! keyed tenant reaches a route, so the host's map never outgrows the edge's key cap,
//! and each view is bounded by the coordinator itself.
//!
//! The operator owns these:
//!
//! | Metric | Unit | Alert |
//! |---|---|---|
//! | `served_total` of `/workspace` | board reads and continues answered, by tenant | none |

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use crate::contracts::ids::TenantId;
use crate::contracts::workspace::{
    ContinueOutcome, ContinueRequest, MissingMooAdapter, WorkspaceError,
};
use crate::executor::workspace_view::{self, View, WorkspaceRow};
use crate::runtime::workspace::ContinueCoordinator;
use lgwks_std::json::{Value, json};

use super::submit::Answer;

/// The workspace route's path below the tenant prefix.
pub(super) const PATH: &str = "/workspace";

/// One tenant's view: the generation it was read at and the coordinator that owns it.
struct Held {
    /// The view's projection.
    view: View,
    /// The one coordinator the tenant's surfaces share.
    coordinator: ContinueCoordinator,
}

/// The keyed tenants' views.
#[derive(Default)]
pub(super) struct Host {
    /// Each tenant's view, in name order.
    views: Mutex<BTreeMap<Box<str>, Held>>,
}

/// The state behind `views`, whole after a panicked holder as everywhere a mutex only
/// guards add-or-replace.
fn lock(views: &Mutex<BTreeMap<Box<str>, Held>>) -> MutexGuard<'_, BTreeMap<Box<str>, Held>> {
    match views.lock() {
        Ok(views) => views,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The tenant's fresh view in `views`: rebuilt when the ledger's read changed, kept
/// when it did not.
fn refreshed<'map>(
    views: &'map mut BTreeMap<Box<str>, Held>,
    tenant: &TenantId,
    rows: &[WorkspaceRow],
) -> Result<&'map mut Held, ViewFault> {
    let name = tenant.to_string();
    if views
        .get(name.as_str())
        .is_some_and(|held| workspace_view::same_generation(rows, &held.view))
    {
        return views.get_mut(name.as_str()).ok_or(ViewFault::Vanished);
    }
    let previous = match views.get(name.as_str()) {
        Some(held) => held.view.revision,
        None => 0,
    };
    let view = workspace_view::project(tenant, rows, previous.saturating_add(1))
        .map_err(|cause| ViewFault::Project(cause.to_string()))?;
    let board =
        workspace_view::board_of(&view).map_err(|cause| ViewFault::Project(cause.to_string()))?;
    let name = Box::from(name);
    let held = match views.entry(name) {
        std::collections::btree_map::Entry::Occupied(slot) => {
            let held = slot.into_mut();
            held.view = view;
            // A changed generation is a teardown: the new board replaces the old, and
            // nothing the absent owner may hold was ever admitted (ADR 0258).
            held.coordinator = ContinueCoordinator::new(board);
            held
        }
        std::collections::btree_map::Entry::Vacant(slot) => slot.insert(Held {
            view,
            coordinator: ContinueCoordinator::new(board),
        }),
    };
    Ok(held)
}

/// The rows one ask projects the view from.
fn rows_of(read: &impl Fn(&str) -> Option<String>) -> Result<Vec<WorkspaceRow>, ViewFault> {
    workspace_view::snapshot(read)
        .map(|(_, rows)| rows)
        .map_err(ViewFault::Read)
}

impl Host {
    /// The tenant's fresh view behind one lock: the rows read, the generation
    /// refreshed, the guard returned for the caller to read through.
    fn locked(
        &self,
        tenant: &TenantId,
        read: &impl Fn(&str) -> Option<String>,
    ) -> Result<MutexGuard<'_, BTreeMap<Box<str>, Held>>, ViewFault> {
        let rows = rows_of(read)?;
        let mut views = lock(&self.views);
        refreshed(&mut views, tenant, &rows)?;
        Ok(views)
    }

    /// The answer to `tenant`'s board read, over the store `read` names.
    pub(super) fn board(
        &self,
        tenant: &TenantId,
        read: &impl Fn(&str) -> Option<String>,
    ) -> Answer {
        let views = match self.locked(tenant, read) {
            Ok(views) => views,
            Err(fault) => return fault.answer(),
        };
        let Some(held) = views.get(tenant.to_string().as_str()) else {
            return ViewFault::Vanished.answer();
        };
        let work: Vec<Value> = held
            .view
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "task_id": entry.row.task_id,
                    "run": entry.run.to_string(),
                    "repo": entry.row.repo,
                    "withdrawing": entry.row.withdrawn,
                    "state": entry.item.state().to_string(),
                })
            })
            .collect();
        Answer::json(
            200,
            &json!({
                "workspace": held.view.scope.workspace.to_string(),
                "revision": held.view.revision,
                "work": work,
            }),
        )
    }

    /// The answer to `tenant`'s Continue of `body` (`{"task_id", "revision"}`), over the
    /// store `read` names. The coordinator validates and retains it; the absent owner
    /// answers `awaiting_dependency`.
    pub(super) fn continue_work(
        &self,
        tenant: &TenantId,
        read: &impl Fn(&str) -> Option<String>,
        body: &[u8],
    ) -> Answer {
        let ask: Value = match lgwks_std::json::from_slice(body) {
            Ok(ask) => ask,
            Err(cause) => return Answer::refused(400, "bad_request", &cause.to_string()),
        };
        let Some(task_id) = ask.get("task_id").and_then(Value::as_str) else {
            return Answer::refused(400, "bad_request", "task_id is missing or not text");
        };
        let Some(revision) = ask.get("revision").and_then(Value::as_u64) else {
            return Answer::refused(400, "bad_request", "revision is missing or not a number");
        };
        let mut views = match self.locked(tenant, read) {
            Ok(views) => views,
            Err(fault) => return fault.answer(),
        };
        let Some(held) = views.get_mut(tenant.to_string().as_str()) else {
            return ViewFault::Vanished.answer();
        };
        let Some(found) = held
            .view
            .entries
            .iter()
            .find(|entry| entry.row.task_id == task_id)
            .map(|entry| (entry.command, entry.run))
        else {
            return Answer::refused(404, "missing_work", "no such task runs for this tenant");
        };
        let (command, run) = found;
        let request = ContinueRequest::new(command, held.view.scope, run, revision);
        let mut owner = MissingMooAdapter::default();
        let outcome = held.coordinator.continue_work(&mut owner, request);
        match outcome {
            Ok(ContinueOutcome::AwaitingDependency) => Answer::json(
                200,
                &json!({
                    "outcome": "awaiting_dependency",
                    "identity": command.to_string(),
                    "task_id": task_id,
                }),
            ),
            Ok(ContinueOutcome::Queued(receipt)) => Answer::json(
                200,
                &json!({
                    "outcome": "queued",
                    "identity": command.to_string(),
                    "operation": receipt.operation.to_string(),
                    "task_id": task_id,
                }),
            ),
            Err(cause) => refused(cause),
        }
    }
}

/// Why a view could not be read or projected.
enum ViewFault {
    /// The ledger or the store refused.
    Read(workspace_view::ViewError),
    /// The projection refused.
    Project(String),
    /// The view vanished under its own refresh; impossible, but never a panic.
    Vanished,
}

impl ViewFault {
    /// The answer a fault is told with: the cause stays named, the status says who acts.
    fn answer(self) -> Answer {
        let (error, detail) = match self {
            Self::Read(cause) => ("workspace_unreadable", cause.to_string()),
            Self::Project(detail) => ("host_fault", detail),
            Self::Vanished => (
                "host_fault",
                String::from("the view vanished under its own refresh"),
            ),
        };
        Answer::json(500, &json!({ "error": error, "detail": detail }))
    }
}

/// The typed coordinator refusal, as the client can act on it.
fn refused(cause: WorkspaceError) -> Answer {
    let status = match cause {
        WorkspaceError::ScopeMismatch | WorkspaceError::OwnerRefused => 403,
        WorkspaceError::MissingWork => 404,
        WorkspaceError::StaleWork
        | WorkspaceError::ConflictingSnapshot
        | WorkspaceError::TerminalWork
        | WorkspaceError::CancellingWork
        | WorkspaceError::ConflictingRetry => 409,
        WorkspaceError::CapacityExceeded | WorkspaceError::OutcomeUnknown => 503,
        WorkspaceError::InvalidTitle | WorkspaceError::InvalidReceipt => 400,
    };
    Answer::json(status, &json!({ "error": cause.to_string() }))
}
