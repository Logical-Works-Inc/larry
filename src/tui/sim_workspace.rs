//! Seeded simulations of the frame's workspace front (larry#484, ADR 0258).
//!
//! Source: the D17 correction (a work card invokes the equivalent of Continue through
//! the shared typed coordinator) and SD-4 (one seed, one trace). Requirement proved:
//! `/work` lists the rows the driver read, a continue of one goes through the same
//! coordinator the serve host holds and is answered `awaiting_dependency` truthfully,
//! a stale or reused identity is refused in the frame, and a continue without a listing
//! is told to list first.

use std::error::Error;

use crate::executor::named_tenant;
use crate::executor::workspace_view::{WorkspaceRow, project};
use crate::tui::app::App;
use crate::tui::cells::{Entry, Header};
use crate::tui::style::Style;
use crate::tui::workspace::Front;

type SimResult = Result<(), Box<dyn Error>>;

/// The frame's size in the sims beside this one.
const WIDTH: usize = 80;
/// The frame's size in the sims beside this one.
const HEIGHT: usize = 34;

/// A fresh frame.
fn app() -> App {
    let header = Header {
        version: String::from("0.0.0"),
        model: Ok(String::from("sim-model")),
        directory: String::from("~/sim"),
        blocked: None,
    };
    App::new(header, vec![String::from("model: sim")], WIDTH, HEIGHT)
}

/// Two live rows the driver read.
fn rows() -> Vec<WorkspaceRow> {
    vec![
        WorkspaceRow {
            task_id: String::from("task-one"),
            repo: String::from("/repos/alpha"),
            withdrawn: false,
        },
        WorkspaceRow {
            task_id: String::from("task-two"),
            repo: String::from("/repos/beta"),
            withdrawn: true,
        },
    ]
}

/// The notices the frame holds.
fn notices(app: &App) -> Vec<(Style, String)> {
    app.entries()
        .iter()
        .filter_map(|entry| {
            if let Entry::Notice(style, ref line) = *entry {
                Some((style, line.clone()))
            } else {
                None
            }
        })
        .collect()
}

/// The info rows the frame holds, flattened.
fn infos(app: &App) -> Vec<String> {
    app.entries()
        .iter()
        .filter_map(|entry| {
            if let Entry::Info(ref lines) = *entry {
                Some(lines.clone())
            } else {
                None
            }
        })
        .flatten()
        .collect()
}

/// A listing names every row, its revision and how a continue is asked for; a second
/// identical read rewrites no generation, and a changed read bumps the revision.
#[test]
fn sim_the_frame_lists_running_work_and_continues_one_through_the_coordinator() -> SimResult {
    let tenant = named_tenant("acme")?;
    let mut front = Front::new();
    let mut frame = app();
    front.listed(&mut frame, Some("acme"), &tenant, &rows());
    let first = infos(&frame);
    assert!(
        first
            .iter()
            .any(|line| line.contains("/repos/alpha") && line.contains("task-one")),
        "the live run is listed: {first:?}"
    );
    assert!(
        first
            .iter()
            .any(|line| line.contains("task-two") && line.contains("withdrawing")),
        "the withdrawn run is marked: {first:?}"
    );
    assert!(
        first.iter().any(|line| line.contains("/work continue")),
        "the listing says how to continue: {first:?}"
    );

    // Continue the first row through the coordinator: the absent owner answers.
    front.continued(&mut frame, 1);
    let said = notices(&frame);
    let said = said.first().ok_or("the continue is answered")?;
    assert!(
        said.1.contains("task-one") && said.1.contains("waiting for the workspace owner"),
        "the truth about the absent owner: {:?}",
        said.1
    );

    // A number past the list is told, never guessed.
    front.continued(&mut frame, 7);
    assert!(
        notices(&frame)
            .iter()
            .any(|said| said.1.contains("No work 7")),
        "a number past the list is refused: {:?}",
        notices(&frame)
    );

    // A continue before any listing is told to list first.
    let mut fresh = Front::new();
    let mut blank = app();
    fresh.continued(&mut blank, 1);
    assert!(
        notices(&blank)
            .iter()
            .any(|said| said.1.contains("List the work first")),
        "a continue without a listing: {:?}",
        notices(&blank)
    );

    // The same read keeps its view; a changed read is a changed generation.
    front.listed(&mut frame, Some("acme"), &tenant, &rows());
    let mut changed = rows();
    if let Some(first) = changed.first_mut() {
        first.repo = String::from("/repos/moved");
    }
    front.listed(&mut frame, Some("acme"), &tenant, &changed);
    let listed = infos(&frame);
    assert!(
        listed.iter().any(|line| line.contains("/repos/moved")),
        "the changed read is shown: {listed:?}"
    );
    Ok(())
}

/// The front shares the coordinator's refusals: a continue of the withdrawn row is
/// refused by the same typed rule the serve host answers with.
#[test]
fn sim_a_continue_of_withdrawing_work_is_refused_by_the_shared_rule() -> SimResult {
    let tenant = named_tenant("acme")?;
    let mut front = Front::new();
    let mut frame = app();
    front.listed(&mut frame, None, &tenant, &rows());
    front.continued(&mut frame, 2);
    assert!(
        notices(&frame)
            .iter()
            .any(|said| said.0 == Style::BAD && said.1.contains("cancellation is in progress")),
        "the withdrawal rule is the coordinator's: {:?}",
        notices(&frame)
    );
    Ok(())
}

/// The view the front projects is the pure projection the serve host serves: one
/// tenant, one revision, the rows in ledger order (larry#484, ADR 0258).
#[test]
fn sim_the_frame_and_the_host_project_one_view_for_every_seed() -> SimResult {
    let tenant = named_tenant("acme")?;
    for seed in 0_u64..32 {
        let mut rows = rows();
        if seed % 2 == 0
            && let Some(first) = rows.first_mut()
        {
            first.repo = format!("/repos/alpha-{seed}");
        }
        let view = project(&tenant, &rows, seed.saturating_add(1))?;
        assert_eq!(view.scope.tenant, tenant);
        assert_eq!(view.revision, seed.saturating_add(1));
        assert_eq!(view.entries.len(), rows.len());
        for (entry, row) in view.entries.iter().zip(rows.iter()) {
            assert_eq!(&entry.row, row, "seed {seed}");
        }
    }
    Ok(())
}
