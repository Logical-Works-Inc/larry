//! Public-interface falsifiers for the bounded workspace projection types. The pure
//! contracts hold no state: the stateful coordinator that answers Continue is the
//! runtime's (`runtime::workspace::sim`), and these only prove the types it is built
//! from (larry#484, ADR 0258). Test owners exercise the constructor bounds; they are
//! not live Moo evidence.

#[path = "support/admitted.rs"]
mod admitted;

use admitted::admitted;
use lgwks_larry::contracts::ids::{ContentDigest, RunId, TenantId, WorkspaceId};
use lgwks_larry::contracts::state::RunState;
use lgwks_larry::contracts::workspace::{
    ContinueOutcome, ContinueRequest, MissingMooAdapter, MooWorkspaceAdapter, WorkBoard, WorkItem,
    WorkVersion, WorkspaceError, WorkspaceScope,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The pure workspace surface answers an outside caller the way its own sims assert:
/// one board, one validated row, one refused other-scope row, and the absent owner
/// boundary that admits nothing. The falsifiers of every rule these types carry are
/// `runtime::workspace::sim`, the one home of the workspace fixtures.
#[test]
fn the_workspace_surface_answers_an_outside_caller() -> TestResult {
    let scope = WorkspaceScope::new(
        admitted(TenantId::from_bytes, [3; 16]),
        admitted(WorkspaceId::from_bytes, [4; 16]),
    );
    let run = admitted(RunId::from_bytes, [5; 16]);
    let version = WorkVersion::new(6, ContentDigest::over(&[b"smoke"]), 0);
    let mut board = WorkBoard::new(scope);
    board.upsert(WorkItem::new(
        scope,
        run,
        "smoke row",
        version,
        RunState::Running,
    )?)?;
    assert_eq!(board.items().len(), 1);
    let stranger = WorkspaceScope::new(
        admitted(TenantId::from_bytes, [6; 16]),
        admitted(WorkspaceId::from_bytes, [4; 16]),
    );
    assert_eq!(
        board.upsert(WorkItem::new(
            stranger,
            run,
            "smoke row",
            version,
            RunState::Running
        )?),
        Err(WorkspaceError::ScopeMismatch)
    );
    let mut owner = MissingMooAdapter::default();
    assert_eq!(
        owner.continue_work(
            ContinueRequest::new(
                admitted(lgwks_larry::contracts::ids::CommandId::from_bytes, [7; 16]),
                scope,
                run,
                6
            ),
            version,
        )?,
        ContinueOutcome::AwaitingDependency
    );
    Ok(())
}
