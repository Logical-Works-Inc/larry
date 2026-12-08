//! The tenant's work board, projected from the runs ledger (larry#484, ADR 0258).
//!
//! The board a surface serves is a projection of the runs Larry really holds: the
//! ledger's live task rows. Every field is read, never invented: the run and command
//! identities are the ones the executor derives for the run (`identity::ids_of`), the
//! tenant and workspace are the authenticated ones (`identity::named_tenant`,
//! `identity::workspace_of`), the baseline digest is the row's own content, the
//! revision binds the projection generation, and the fence is zero because no Moo
//! claim exists yet — the shipped owner boundary is
//! [`crate::contracts::workspace::MissingMooAdapter`], which admits nothing. The
//! projection is disposable: the coordinator's retry identities live inside one view
//! generation, and durable identity across a rebuild belongs to the owner (ADR 0258).

use lgwks_macros::Error;

use crate::contracts::ids::{CommandId, ContentDigest, RunId, TenantId};
use crate::contracts::state::RunState;
use crate::contracts::workspace::{
    MAX_WORK_TITLE_BYTES, WorkBoard, WorkItem, WorkVersion, WorkspaceError, WorkspaceScope,
};
use crate::executor::identity::{ids_of, named_tenant, workspace_of};

use super::ExecError;

/// Why a workspace view could not be projected or read.
#[derive(Debug, Error)]
#[non_exhaustive]
pub(crate) enum ViewError {
    /// The store or the state directory refused.
    #[error("{0}")]
    Store(#[source] ExecError),
    /// A tenant's row text or a derived identifier refused.
    #[error("workspace tenant: {0}")]
    Tenant(#[source] ExecError),
    /// The stored tenant row is not the 32 hex characters of a tenant id.
    #[error("the stored tenant row is not tenant hex")]
    TenantHex(#[source] lgwks_std::hex::DecodeError),
    /// No store holds work and `LARRY_TENANT` names no tenant.
    #[error("no store holds work and LARRY_TENANT is unset")]
    NoTenant,
    /// A row no valid descriptor can hold.
    #[error("{0}")]
    Descriptor(#[source] WorkspaceError),
}

/// One live task row the ledger holds, as the surface reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceRow {
    /// The task id the run was filed under.
    pub(crate) task_id: String,
    /// The repository the run works on, which names it to a person.
    pub(crate) repo: String,
    /// Whether the operator withdrew the run.
    pub(crate) withdrawn: bool,
}

impl WorkspaceRow {
    /// What the row's projection binds: the digest a changed row changes under.
    fn baseline(&self) -> ContentDigest {
        let flag: &[u8] = if self.withdrawn {
            b"withdrawn"
        } else {
            b"live"
        };
        ContentDigest::over(&[
            self.task_id.as_bytes(),
            b"\0",
            self.repo.as_bytes(),
            b"\0",
            flag,
        ])
    }

    /// The row's owner-observed binding: its content as the baseline, `revision` as the
    /// projection revision, and fence zero because no Moo claim exists (ADR 0258).
    fn version(&self, revision: u64) -> WorkVersion {
        WorkVersion::new(revision, self.baseline(), 0)
    }

    /// The row's observed state: a withdrawn run is cancelling until it ends.
    fn state(&self) -> RunState {
        if self.withdrawn {
            RunState::Cancelling
        } else {
            RunState::Running
        }
    }
}

/// One row projected into the pure board types, in the ledger's order.
#[derive(Debug)]
pub(crate) struct Entry {
    /// The row the projection read.
    pub(crate) row: WorkspaceRow,
    /// The run's identity.
    pub(crate) run: RunId,
    /// The command identity a Continue of the run carries.
    pub(crate) command: CommandId,
    /// The validated board descriptor.
    pub(crate) item: WorkItem,
}

/// One view generation: the scope, its revision and the rows it was read from.
#[derive(Debug)]
pub(crate) struct View {
    /// The authenticated scope every row carries.
    pub(crate) scope: WorkspaceScope,
    /// The generation's revision, one past the last changed generation.
    pub(crate) revision: u64,
    /// The rows, in ledger order.
    pub(crate) entries: Vec<Entry>,
}

/// Whether `rows` is the same read `view` was projected from.
#[must_use]
pub(crate) fn same_generation(rows: &[WorkspaceRow], view: &View) -> bool {
    rows.len() == view.entries.len()
        && rows
            .iter()
            .zip(view.entries.iter())
            .all(|(row, entry)| &entry.row == row)
}

/// The pure board `view` projects, for the coordinator to own.
///
/// # Errors
///
/// [`ViewError::Descriptor`] when a row no valid descriptor holds.
pub(crate) fn board_of(view: &View) -> Result<WorkBoard, ViewError> {
    let mut board = WorkBoard::new(view.scope);
    for entry in &view.entries {
        board
            .upsert(entry.item.clone())
            .map_err(ViewError::Descriptor)?;
    }
    Ok(board)
}

/// Projects `rows` as `tenant`'s workspace at `revision`.
///
/// # Errors
///
/// [`ViewError::Tenant`] when a derived identifier refuses, and
/// [`ViewError::Descriptor`] for a row no valid descriptor can hold.
pub(crate) fn project(
    tenant: &TenantId,
    rows: &[WorkspaceRow],
    revision: u64,
) -> Result<View, ViewError> {
    let scope = WorkspaceScope::new(*tenant, workspace_of(tenant).map_err(ViewError::Tenant)?);
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let (run, _, command) = ids_of(&row.task_id).map_err(ViewError::Tenant)?;
        let item = WorkItem::new(
            scope,
            run,
            &title(&row.repo),
            row.version(revision),
            row.state(),
        )
        .map_err(ViewError::Descriptor)?;
        entries.push(Entry {
            row: row.clone(),
            run,
            command,
            item,
        });
    }
    Ok(View {
        scope,
        revision,
        entries,
    })
}

/// The display title of a row: the repository, cut at the byte bound on a character
/// boundary when a path outgrows the card. Identity fields are never cut.
fn title(repo: &str) -> String {
    let mut cut = 0_usize;
    repo.chars()
        .take_while(|character| match cut.checked_add(character.len_utf8()) {
            Some(next) if next <= MAX_WORK_TITLE_BYTES => {
                cut = next;
                true
            }
            _ => false,
        })
        .collect()
}

/// The selected tenant beside its live rows, or an empty list when no run ever made a
/// store (a question about work never creates one).
///
/// # Errors
///
/// [`ViewError::Store`] for the state directory and store refusals,
/// [`ViewError::TenantHex`] for a stored tenant row that is not tenant hex, and
/// [`ViewError::NoTenant`] when no store exists and `LARRY_TENANT` names no tenant.
pub(crate) fn snapshot(
    read: &impl Fn(&str) -> Option<String>,
) -> Result<(TenantId, Vec<WorkspaceRow>), ViewError> {
    let (hex, rows) = super::ledger::runs::workspace_rows(read).map_err(ViewError::Store)?;
    if hex.is_empty() {
        // No store holds work; the tenant is the one the environment names.
        let tenant = read("LARRY_TENANT")
            .filter(|value| !value.is_empty())
            .map(|name| named_tenant(&name).map_err(ViewError::Tenant))
            .transpose()?
            .ok_or(ViewError::NoTenant)?;
        return Ok((tenant, Vec::new()));
    }
    let mut bytes = [0_u8; 16];
    lgwks_std::hex::decode_into(&hex, &mut bytes).map_err(ViewError::TenantHex)?;
    let tenant = TenantId::from_bytes(bytes)
        .map_err(ExecError::Identifier)
        .map_err(ViewError::Tenant)?;
    let rows = rows
        .into_iter()
        .map(|(task_id, repo, withdrawn)| WorkspaceRow {
            task_id,
            repo,
            withdrawn,
        })
        .collect();
    Ok((tenant, rows))
}

#[cfg(test)]
#[path = "sim_workspace_view.rs"]
mod sim;
