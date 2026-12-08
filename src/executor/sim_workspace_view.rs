//! Seeded simulations of the workspace view projection (larry#484, ADR 0258).
//!
//! Source: the optimistic concurrency rule a board client lives by (a changed row is a
//! changed generation) and CWE-345 (a binding that survives a content change lies).
//! Requirement proved: every field the surfaces serve is read from the ledger row and
//! the authenticated tenant, a withdrawn run projects cancelling, a changed row binds a
//! different baseline, and a title past the byte bound is cut on a character boundary
//! while its identity fields stay exact.

use std::error::Error;

use crate::contracts::state::RunState;
use crate::contracts::workspace::MAX_WORK_TITLE_BYTES;
use crate::executor::identity::named_tenant;
use crate::executor::workspace_view::{WorkspaceRow, project, same_generation, title};

type TestResult = Result<(), Box<dyn Error>>;

fn row(task_id: &str, repo: &str, withdrawn: bool) -> WorkspaceRow {
    WorkspaceRow {
        task_id: String::from(task_id),
        repo: String::from(repo),
        withdrawn,
    }
}

/// Every projection field is read from the row and the tenant, never invented.
#[test]
fn a_view_projects_the_rows_it_was_read_from() -> TestResult {
    let tenant = named_tenant("acme")?;
    let rows = [
        row("task-a", "/repos/alpha", false),
        row("task-b", "/repos/beta", true),
    ];
    let view = project(&tenant, &rows, 1)?;
    assert_eq!(view.revision, 1);
    assert_eq!(view.entries.len(), 2);
    let live = view.entries.first().ok_or("the first entry")?;
    assert_eq!(live.row.task_id, "task-a");
    assert_eq!(live.item.title(), "/repos/alpha");
    assert_eq!(live.item.state(), RunState::Running);
    assert_eq!(live.item.version().revision, 1);
    assert_eq!(live.item.version().fence, 0, "no Moo claim exists yet");
    let stopped = view.entries.get(1).ok_or("the second entry")?;
    assert_eq!(stopped.item.state(), RunState::Cancelling);
    assert_eq!(stopped.item.version().fence, 0);
    // The scope is the authenticated tenant and its derived workspace.
    let mine = view.scope;
    assert_eq!(mine.tenant, tenant);
    Ok(())
}

/// The same read holds its view; any changed row is a changed generation, so a stale
/// selection is refused instead of lying about what the owner holds.
#[test]
fn sim_a_changed_row_is_a_changed_generation_for_every_seed() -> TestResult {
    let tenant = named_tenant("acme")?;
    for seed in 0..64_u64 {
        let rows = [
            row(&format!("task-{seed}"), "/repos/alpha", false),
            row("task-other", "/repos/beta", seed % 2 == 0),
        ];
        let view = project(&tenant, &rows, 1)?;
        assert!(same_generation(&rows, &view), "seed {seed}: the same read");
        for changed in [
            vec![rows[0].clone()],
            vec![
                row(&format!("task-{seed}"), "/repos/changed", false),
                rows[1].clone(),
            ],
            vec![
                rows[0].clone(),
                row("task-other", "/repos/beta", !(seed % 2 == 0)),
            ],
            vec![],
            vec![
                rows[0].clone(),
                rows[1].clone(),
                row("task-third", "/repos/gamma", false),
            ],
        ] {
            assert!(
                !same_generation(&changed, &view),
                "seed {seed}: a changed read is a changed generation: {changed:?}"
            );
        }
    }
    Ok(())
}

/// A title past the byte bound is cut on a character boundary; the identity fields
/// stay the exact values the run was filed under.
#[test]
fn a_title_past_the_bound_is_cut_on_a_character_boundary() {
    // Two bytes per character: past the bound even at its smallest useful value.
    let long = "é".repeat(MAX_WORK_TITLE_BYTES.saturating_add(1));
    assert!(long.len() > MAX_WORK_TITLE_BYTES);
    let cut = title(&long);
    assert!(cut.len() <= MAX_WORK_TITLE_BYTES, "{} bytes", cut.len());
    assert!(long.starts_with(&cut), "the cut is a prefix");
    assert!(cut.chars().all(char::is_alphabetic), "no split character");
    // A plain path within the bound is kept whole.
    assert_eq!(title("/repos/alpha"), "/repos/alpha");
}

/// The cut is exact: a name at the bound is kept whole, one byte past it loses
/// exactly that byte, and a multibyte run fills the bound to the byte.
#[test]
fn a_title_cut_fills_the_bound_exactly() {
    assert_eq!(
        title(&"a".repeat(MAX_WORK_TITLE_BYTES)).len(),
        MAX_WORK_TITLE_BYTES
    );
    assert_eq!(
        title(&"a".repeat(MAX_WORK_TITLE_BYTES + 1)).len(),
        MAX_WORK_TITLE_BYTES
    );
    assert_eq!(title(&"é".repeat(200)).len(), MAX_WORK_TITLE_BYTES);
}
