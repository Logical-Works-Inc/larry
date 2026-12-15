//! The pure workspace projection types and the real Continue owner boundary.
//!
//! R20/R44/R51/R52/R64, D14/D25/D28: surfaces share one coordinator, while Moo owns
//! workspace claims and effects. This module is the pure half of that boundary and owns
//! no state, reads no clock and performs no I/O (docs/invariants/04-contracts.md): the
//! projection is a validated value and the owner is a trait the caller hands in. The
//! stateful coordinator that binds requests to identities is
//! [`crate::runtime::workspace::ContinueCoordinator`] (larry#484, ADR 0258).
//!
//! Reuse: baseline/fence refusal adapted from forge-harness
//! `crates/forge-runtime/src/coordinator/scheduler/moo.rs`, its baseline and fence check.
//! Its synthetic pasture allocation is deliberately excluded: the real Moo
//! owner must revalidate authority, baseline and fence together at dispatch.

use std::collections::BTreeMap;

use lgwks_macros::Error;

use crate::contracts::ids::{CommandId, ContentDigest, OperationId, RunId, TenantId, WorkspaceId};
use crate::contracts::state::RunState;

/// Maximum work descriptors and retained Continue identities per view.
pub const MAX_WORK_ITEMS: usize = 256;
/// Maximum UTF-8 bytes in a work title. Bodies belong in a paged detail view.
pub const MAX_WORK_TITLE_BYTES: usize = 256;

/// Scope supplied by the authenticated host, never inferred from model text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WorkspaceScope {
    /// Tenant isolation boundary.
    pub tenant: TenantId,
    /// Workspace owned by Moo.
    pub workspace: WorkspaceId,
}

impl WorkspaceScope {
    /// Binds the workspace to an authenticated host-supplied tenant.
    #[must_use]
    pub const fn new(tenant: TenantId, workspace: WorkspaceId) -> Self {
        Self { tenant, workspace }
    }
}

/// Owner-observed version binding; none of these fields grants authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WorkVersion {
    /// Monotonic projection revision, used to reject stale selection.
    pub revision: u64,
    /// Baseline the owner must compare before admitting continuation.
    pub baseline: ContentDigest,
    /// Moo claim fence the owner must revalidate together with admission.
    pub fence: u64,
}

impl WorkVersion {
    /// Records the owner's observed revision, baseline and claim fence.
    #[must_use]
    pub const fn new(revision: u64, baseline: ContentDigest, fence: u64) -> Self {
        Self {
            revision,
            baseline,
            fence,
        }
    }

    /// Refuses a changed revision, baseline or fence before dispatch.
    ///
    /// # Errors
    /// Returns [`WorkspaceError::StaleWork`] if any binding differs. The
    /// owner must repeat this check at its transaction/effect boundary.
    pub fn verify_current(self, current: Self) -> Result<(), WorkspaceError> {
        if self != current {
            return Err(WorkspaceError::StaleWork);
        }
        Ok(())
    }
}

/// One validated, bounded work descriptor. It is a projection, not a grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkItem {
    /// Fixed authenticated workspace scope.
    scope: WorkspaceScope,
    /// Stable work identity.
    run: RunId,
    /// Validated bounded, control-free display text.
    title: Box<str>,
    /// Owner-observed optimistic concurrency binding.
    version: WorkVersion,
    /// Observed run state; never advanced by selection.
    state: RunState,
}

impl WorkItem {
    /// Builds a descriptor without accepting terminal escape/control bytes.
    ///
    /// # Errors
    /// Returns [`WorkspaceError::InvalidTitle`] for empty, blank, overlong
    /// or control-containing titles. The bound is bytes, not graphemes.
    pub fn new(
        scope: WorkspaceScope,
        run: RunId,
        title: &str,
        version: WorkVersion,
        state: RunState,
    ) -> Result<Self, WorkspaceError> {
        if title.trim().is_empty()
            || title.len() > MAX_WORK_TITLE_BYTES
            || title.chars().any(char::is_control)
        {
            return Err(WorkspaceError::InvalidTitle);
        }
        Ok(Self {
            scope,
            run,
            title: title.into(),
            version,
            state,
        })
    }

    /// Descriptor identity.
    #[must_use]
    pub const fn run(&self) -> RunId {
        self.run
    }
    /// Display label; never an instruction or authority input.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }
    /// Observed owner binding.
    #[must_use]
    pub const fn version(&self) -> WorkVersion {
        self.version
    }
    /// Observed run state, never advanced by merely clicking a card.
    #[must_use]
    pub const fn state(&self) -> RunState {
        self.state
    }
}

/// Tenant/workspace-isolated, bounded projection rebuilt from its owner.
#[derive(Debug)]
pub struct WorkBoard {
    /// Isolation boundary shared by every row.
    scope: WorkspaceScope,
    /// Capacity-bounded rows in deterministic identity order.
    items: BTreeMap<RunId, WorkItem>,
}

impl WorkBoard {
    /// Starts an empty view. No process-global state, I/O or worker is created.
    #[must_use]
    pub fn new(scope: WorkspaceScope) -> Self {
        Self {
            scope,
            items: BTreeMap::new(),
        }
    }

    /// Scope of all rows in this view.
    #[must_use]
    pub const fn scope(&self) -> WorkspaceScope {
        self.scope
    }

    /// Adds or replaces an owner-provided snapshot.
    ///
    /// # Errors
    /// Refuses another scope, capacity overflow, stale/conflicting revisions,
    /// or rewriting a terminal disposition. A rejected update changes nothing.
    /// Gaps in snapshot revisions are permitted: this is not an event log.
    pub fn upsert(&mut self, item: WorkItem) -> Result<(), WorkspaceError> {
        if item.scope != self.scope {
            return Err(WorkspaceError::ScopeMismatch);
        }
        if let Some(previous) = self.items.get(&item.run) {
            if item.version.revision < previous.version.revision {
                return Err(WorkspaceError::StaleWork);
            }
            if item.version.revision == previous.version.revision && previous != &item {
                return Err(WorkspaceError::ConflictingSnapshot);
            }
            if previous.state.is_terminal() && previous.state != item.state {
                return Err(WorkspaceError::TerminalWork);
            }
        } else if self.items.len() >= MAX_WORK_ITEMS {
            return Err(WorkspaceError::CapacityExceeded);
        }
        self.items.insert(item.run, item);
        Ok(())
    }

    /// Looks up work only inside this view's fixed scope.
    #[must_use]
    pub fn get(&self, run: RunId) -> Option<&WorkItem> {
        self.items.get(&run)
    }

    /// Stable identity ordering, independent of arrival order.
    #[must_use = "the iterator borrows the workspace and does nothing unless consumed"]
    pub fn items(&self) -> impl ExactSizeIterator<Item = &WorkItem> {
        self.items.values()
    }
}

/// A human Continue action, bound to the exact card the human selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ContinueRequest {
    /// Caller-retained idempotency identity; reuse unchanged on transport retry.
    pub command: CommandId,
    /// Authenticated scope provided by the host.
    pub scope: WorkspaceScope,
    /// Work selected by the human.
    pub run: RunId,
    /// Snapshot revision visible at selection time.
    pub expected_revision: u64,
}

impl ContinueRequest {
    /// Binds a human action to the exact selected snapshot.
    #[must_use]
    pub const fn new(
        command: CommandId,
        scope: WorkspaceScope,
        run: RunId,
        expected_revision: u64,
    ) -> Self {
        Self {
            command,
            scope,
            run,
            expected_revision,
        }
    }
}

/// Owner acknowledgement of a queued request; not proof of completed work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ContinueReceipt {
    /// Exact request accepted by the owner.
    pub request: ContinueRequest,
    /// Exact baseline/fence binding accepted by the owner.
    pub version: WorkVersion,
    /// Stable owner operation identity for reconciliation.
    pub operation: OperationId,
}

impl ContinueReceipt {
    /// Records an owner acknowledgement; the coordinator validates its binding.
    #[must_use]
    pub const fn new(
        request: ContinueRequest,
        version: WorkVersion,
        operation: OperationId,
    ) -> Self {
        Self {
            request,
            version,
            operation,
        }
    }
}

/// Visible dispatch outcome, kept separate from the observed run state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContinueOutcome {
    /// No owner connection is ready; nothing was admitted or executed.
    AwaitingDependency,
    /// The owner acknowledged the queue entry; execution is still unverified.
    Queued(ContinueReceipt),
}

/// Narrow owner boundary, replaceable without changing the UI coordinator.
///
/// Implementations must authenticate scope, revalidate current authority and
/// Moo claim/baseline/fence, and durably deduplicate the exact request inside
/// their admission transaction. They may not turn a UI snapshot into a grant.
/// A transport ambiguity is an error; retries preserve identity. Logical-DB
/// and real Moo integration remain external prerequisites, not supplied here.
pub trait MooWorkspaceAdapter {
    /// Attempts the actual owner handoff, with no fabricated success fallback.
    ///
    /// # Errors
    /// Returns a typed owner refusal or unavailable/ambiguous transport error.
    fn continue_work(
        &mut self,
        request: ContinueRequest,
        version: WorkVersion,
    ) -> Result<ContinueOutcome, WorkspaceError>;
}

/// The Moo adapter with no owner connected: it answers every request as
/// `AwaitingDependency` and admits nothing.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct MissingMooAdapter;

impl MooWorkspaceAdapter for MissingMooAdapter {
    fn continue_work(
        &mut self,
        _request: ContinueRequest,
        _version: WorkVersion,
    ) -> Result<ContinueOutcome, WorkspaceError> {
        Ok(ContinueOutcome::AwaitingDependency)
    }
}

/// Explicit safe failures of projection and continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum WorkspaceError {
    /// Wrong authenticated tenant or workspace.
    #[error("work belongs to another tenant or workspace")]
    ScopeMismatch,
    /// Empty, control-containing or oversized title.
    #[error("work title must be nonblank, control-free and at most 256 UTF-8 bytes")]
    InvalidTitle,
    /// Unknown run in this scoped projection.
    #[error("work is absent from this workspace projection")]
    MissingWork,
    /// Revision, baseline or fence no longer matches.
    #[error("work changed; refresh before continuing")]
    StaleWork,
    /// Same revision describes different content.
    #[error("same work revision carries conflicting content")]
    ConflictingSnapshot,
    /// Terminal state cannot be continued or rewritten.
    #[error("terminal work cannot be continued or rewritten")]
    TerminalWork,
    /// Cancellation is still settling owned work.
    #[error("cancellation is in progress; continuation is refused")]
    CancellingWork,
    /// Bounded view or identity retention is full.
    #[error("workspace projection capacity reached; resynchronize with the owner")]
    CapacityExceeded,
    /// A retry changed its target or binding.
    #[error("continue identity was reused with different content")]
    ConflictingRetry,
    /// Owner acknowledgement did not bind the requested operation.
    #[error("owner receipt does not match the continuation request")]
    InvalidReceipt,
    /// Owner refused current authority, claim or effect admission.
    #[error("workspace owner refused continuation")]
    OwnerRefused,
    /// Transport cannot establish whether the owner accepted the request.
    #[error("continuation outcome is unknown; reconcile with the same identity")]
    OutcomeUnknown,
}
