//! `/work`: the frame's window on the tenant's workspace and its Continue route
//! (larry#484, ADR 0258).
//!
//! The driver reads the tenant's live task rows (the one I/O here) and hands them to
//! [`Front`], which projects the same view generation the serve host projects and holds
//! the same [`ContinueCoordinator`]. `/work continue <n>` issues the Continue through
//! the coordinator; the shipped owner boundary is [`MissingMooAdapter`], so the honest
//! answers are `awaiting_dependency` or a typed refusal — never a fabricated queue.

use crate::contracts::ids::TenantId;
use crate::contracts::workspace::{
    ContinueOutcome, ContinueRequest, MissingMooAdapter, WorkspaceError,
};
use crate::executor::workspace_view::{self, View, WorkspaceRow};
use crate::runtime::workspace::ContinueCoordinator;

use super::app::App;
use super::cells::Entry;
use super::style::Style;

/// What `/work` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceCommand {
    /// List the tenant's running work.
    List,
    /// Continue the work the last list showed at this one-based number.
    Continue(usize),
}

/// The frame's workspace view and its coordinator.
pub(crate) struct Front {
    /// The view generation the last list projected, when one was read.
    view: Option<View>,
    /// The coordinator that owns the view's retry identities.
    coordinator: Option<ContinueCoordinator>,
}

impl Front {
    /// A front with nothing listed yet.
    pub(crate) const fn new() -> Self {
        Self {
            view: None,
            coordinator: None,
        }
    }

    /// Shows the driver's read of the tenant's work, keeping the view generation when
    /// the read is the one already shown.
    pub(crate) fn listed(
        &mut self,
        app: &mut App,
        name: Option<&str>,
        tenant: &TenantId,
        rows: &[WorkspaceRow],
    ) {
        let rebuild = !self
            .view
            .as_ref()
            .is_some_and(|view| workspace_view::same_generation(rows, view));
        if rebuild {
            let previous = match self.view.as_ref() {
                Some(view) => view.revision,
                None => 0,
            };
            let projected = workspace_view::project(tenant, rows, previous.saturating_add(1))
                .and_then(|view| workspace_view::board_of(&view).map(|board| (view, board)));
            match projected {
                Ok((view, board)) => {
                    self.coordinator = Some(ContinueCoordinator::new(board));
                    self.view = Some(view);
                }
                Err(cause) => {
                    app.push(Entry::Notice(Style::BAD, format!("/work: {cause}")));
                    return;
                }
            }
        }
        self.show(app, name);
    }

    /// Pushes the listing the view holds, as the person reads it.
    fn show(&self, app: &mut App, name: Option<&str>) {
        let Some(view) = self.view.as_ref() else {
            return;
        };
        let whose = match name {
            Some(name) => format!("{name}'s workspace"),
            None => String::from("the workspace"),
        };
        let mut lines = vec![format!(
            "{whose}, revision {}: {} running",
            view.revision,
            view.entries.len()
        )];
        for (index, entry) in view.entries.iter().enumerate() {
            let marker = if entry.row.withdrawn {
                " (withdrawing)"
            } else {
                ""
            };
            lines.push(format!(
                "  {}. {} — {}{marker}",
                index.saturating_add(1),
                entry.row.repo,
                entry.row.task_id
            ));
        }
        if !view.entries.is_empty() {
            lines.push(String::from(
                "Continue one with /work continue <n>. The workspace owner is not \
                 connected yet, so nothing is admitted.",
            ));
        }
        app.push(Entry::Info(lines));
    }

    /// Answers `/work continue <n>`: validated and retained by the coordinator.
    pub(crate) fn continued(&mut self, app: &mut App, number: usize) {
        let Some(view) = self.view.as_ref() else {
            app.push(Entry::Notice(
                Style::WARN,
                String::from("List the work first: /work."),
            ));
            return;
        };
        let Some(entry) = number
            .checked_sub(1)
            .and_then(|index| view.entries.get(index))
        else {
            app.push(Entry::Notice(
                Style::WARN,
                format!(
                    "No work {number}: the list shows {} rows.",
                    view.entries.len()
                ),
            ));
            return;
        };
        let request = ContinueRequest::new(
            entry.command,
            view.scope,
            entry.run,
            entry.item.version().revision,
        );
        let said = match self.coordinator.as_mut() {
            Some(coordinator) => {
                let mut owner = MissingMooAdapter::default();
                coordinator.continue_work(&mut owner, request)
            }
            None => Err(WorkspaceError::MissingWork),
        };
        match said {
            Ok(ContinueOutcome::AwaitingDependency) => app.push(Entry::Notice(
                Style::WARN,
                format!(
                    "Continued {}: waiting for the workspace owner; nothing was admitted \
                     and the request is kept under its identity. Ask again any time.",
                    entry.row.task_id
                ),
            )),
            Ok(ContinueOutcome::Queued(receipt)) => app.push(Entry::Notice(
                Style::GOOD,
                format!(
                    "Continued {}: the workspace owner queued it (operation {}).",
                    entry.row.task_id, receipt.operation
                ),
            )),
            Err(cause) => app.push(Entry::Notice(
                Style::BAD,
                format!("Continue refused: {cause}."),
            )),
        }
    }
}
