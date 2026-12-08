//! The one Continue route shared by every surface (larry#484, ADR 0258).
//!
//! R20/R44/R51/R52/R64, D14/D25/D28: the TUI and `larry serve` issue Continue through
//! this one coordinator, while Moo owns workspace claims and effects. The pure types
//! (the board, the request, the receipt, the owner boundary) stay in
//! [`crate::contracts::workspace`]; the coordinator is the stateful half and lives in
//! the runtime, which is where Larry keeps state, so the contracts' no-state line
//! (`docs/invariants/04-contracts.md`) holds. A view generation owns one coordinator;
//! the surfaces rebuild the generation from the ledger's read, never through a
//! snapshot pushed into a live board.
//!
//! The coordinator owns at most [`MAX_WORK_ITEMS`](crate::contracts::workspace::MAX_WORK_ITEMS)
//! descriptors and as many retry identities until view teardown. It never evicts an
//! identity the owner may hold to admit more work; when the history is full, one the
//! owner certainly did not admit gives up its slot. Durable retry identity across
//! restart belongs to the owner, not this disposable view.

use std::collections::BTreeMap;

use crate::contracts::ids::CommandId;
use crate::contracts::state::RunState;
use crate::contracts::workspace::{
    ContinueOutcome, ContinueReceipt, ContinueRequest, MAX_WORK_ITEMS, MooWorkspaceAdapter,
    WorkBoard, WorkVersion, WorkspaceError,
};

/// What the owner may hold of one Continue. It only moves away from
/// `NotAdmitted`: a later refusal cannot take back what an earlier attempt of
/// unknown outcome may have admitted.
#[derive(Debug, Clone, Copy)]
enum Held {
    /// Every answer so far admitted nothing: disconnected or refused.
    NotAdmitted,
    /// An error or a mismatched receipt leaves admission open.
    Unknown,
    /// The validated owner acknowledgement.
    Queued(ContinueReceipt),
}

/// Retained identity and acknowledgement for one bounded retry slot.
#[derive(Debug)]
struct Attempt {
    /// Immutable request content for conflict detection.
    request: ContinueRequest,
    /// Original baseline and fence binding.
    version: WorkVersion,
    /// What the owner may hold.
    held: Held,
}

/// Single Continue route shared by selection, keyboard and explicit commands.
///
/// It never turns a UI snapshot into a grant: every dispatch goes to the adapter the
/// caller hands in, and a disconnected owner is answered [`ContinueOutcome::AwaitingDependency`],
/// never a fabricated queue. The TUI front and the serve host each hold one per view;
/// the type carries no clock, no I/O and no thread of its own.
#[derive(Debug)]
pub(crate) struct ContinueCoordinator {
    /// Disposable authenticated projection.
    board: WorkBoard,
    /// Bounded identity history, never silently evicted.
    attempts: BTreeMap<CommandId, Attempt>,
}

impl ContinueCoordinator {
    /// Takes ownership of an already-scoped projection.
    #[must_use]
    pub(crate) fn new(board: WorkBoard) -> Self {
        Self {
            board,
            attempts: BTreeMap::new(),
        }
    }

    /// Issues Continue to the real owner boundary, or reports its absence.
    ///
    /// # Errors
    /// Refuses wrong scope, unknown/terminal/cancelling work, stale revision,
    /// changed content under one command ID, capacity exhaustion, mismatched
    /// owner receipts, and owner errors. Every refusal preserves observed run
    /// state. A queued replay returns its original receipt without redispatch.
    pub(crate) fn continue_work(
        &mut self,
        adapter: &mut impl MooWorkspaceAdapter,
        request: ContinueRequest,
    ) -> Result<ContinueOutcome, WorkspaceError> {
        if request.scope != self.board.scope() {
            return Err(WorkspaceError::ScopeMismatch);
        }
        if let Some(attempt) = self.attempts.get(&request.command) {
            if attempt.request != request {
                return Err(WorkspaceError::ConflictingRetry);
            }
            if let Held::Queued(receipt) = attempt.held {
                return Ok(ContinueOutcome::Queued(receipt));
            }
        }
        let item = self
            .board
            .get(request.run)
            .ok_or(WorkspaceError::MissingWork)?;
        if item.version().revision != request.expected_revision {
            return Err(WorkspaceError::StaleWork);
        }
        if item.state().is_terminal() {
            return Err(WorkspaceError::TerminalWork);
        }
        if item.state() == RunState::Cancelling {
            return Err(WorkspaceError::CancellingWork);
        }
        let version = item.version();
        if !self.attempts.contains_key(&request.command) {
            self.make_room()?;
        }
        let attempt = self.attempts.entry(request.command).or_insert(Attempt {
            request,
            version,
            held: Held::NotAdmitted,
        });
        attempt.version.verify_current(version)?;
        match adapter.continue_work(request, version) {
            Ok(ContinueOutcome::Queued(receipt)) => {
                if receipt.request != request || receipt.version != version {
                    attempt.held = Held::Unknown;
                    return Err(WorkspaceError::InvalidReceipt);
                }
                attempt.held = Held::Queued(receipt);
                Ok(ContinueOutcome::Queued(receipt))
            }
            Ok(ContinueOutcome::AwaitingDependency) => Ok(ContinueOutcome::AwaitingDependency),
            Err(WorkspaceError::OwnerRefused) => Err(WorkspaceError::OwnerRefused),
            // Any other error may follow an admission, so the identity is kept.
            Err(cause) => {
                attempt.held = Held::Unknown;
                Err(cause)
            }
        }
    }

    /// Leaves a slot for one new identity, taking it from a Continue the owner
    /// never admitted when the history is full.
    fn make_room(&mut self) -> Result<(), WorkspaceError> {
        if self.attempts.len() < MAX_WORK_ITEMS {
            return Ok(());
        }
        let spent = self
            .attempts
            .iter()
            .find(|&(_, attempt)| matches!(attempt.held, Held::NotAdmitted))
            .map(|(command, _)| *command)
            .ok_or(WorkspaceError::CapacityExceeded)?;
        self.attempts.remove(&spent);
        Ok(())
    }
}

#[cfg(test)]
#[path = "sim_workspace.rs"]
mod sim;
