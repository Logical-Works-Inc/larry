//! The checkpoint rows' contract (larry#886). Source: CWE-770 (a store with no bound grows
//! until the disk is full) and CWE-639 (one tenant reads another's row by its key).

use lgwks_std::json::{Value, json};

use super::{Checkpoint, CheckpointError};
use crate::executor::Ledger;
use crate::executor::sim_gateway::TestResult;
use crate::json_at::At;

/// A row of `tenant` for `task_id` before `step` steps.
fn row<'a>(tenant: &'a str, task_id: &'a str, step: usize) -> Checkpoint<'a> {
    Checkpoint {
        tenant,
        task_id,
        step,
        base: Some("base"),
        tree: Some(format!("tree-{step}")),
        state: json!({ "step": step }),
    }
}

/// A rewrite keeps one row a session; a new session past the bound lets the tenant's oldest
/// row go and never another tenant's; a load reads one tenant's row alone, newest first in
/// the list; a state past the byte bound writes nothing and keeps the row before it.
#[test]
fn checkpoints_keep_one_row_a_session_within_the_tenant_bound() -> TestResult {
    let directory = crate::executor::sim_tree::scratch("larry-checkpoints")?;
    let ledger = Ledger::open(&directory)?;
    ledger.checkpoint_save(&row("t", "a", 0), 2, 1 << 10)?;
    ledger.checkpoint_save(&row("t", "a", 1), 2, 1 << 10)?;
    ledger.checkpoint_save(&row("u", "z", 0), 2, 1 << 10)?;
    ledger.checkpoint_save(&row("t", "b", 0), 2, 1 << 10)?;
    let listed = ledger.checkpoint_list("t")?;
    let ids: Vec<&Value> = listed
        .iter()
        .map(|row| row.at("/task_id"))
        .collect::<Result<_, _>>()?;
    assert_eq!(
        ids,
        [&json!("b"), &json!("a")],
        "one row a session, newest first"
    );
    let held = ledger.checkpoint_load("t", "a")?.ok_or("row a is gone")?;
    assert_eq!(held.at("/step")?, &json!(1), "the rewrite is the row");
    assert_eq!(held.at("/tree")?, &json!("tree-1"));
    assert_eq!(held.at("/state")?, &json!({ "step": 1 }));
    ledger.checkpoint_save(&row("t", "c", 0), 2, 1 << 10)?;
    assert_eq!(
        ledger.checkpoint_load("t", "a")?,
        None,
        "the oldest row went"
    );
    assert!(ledger.checkpoint_load("t", "b")?.is_some());
    assert!(
        ledger.checkpoint_load("u", "z")?.is_some(),
        "one tenant's bound is not another's"
    );
    assert_eq!(
        ledger.checkpoint_load("u", "b")?,
        None,
        "no tenant reads another's row"
    );
    let big = Checkpoint {
        state: json!({ "text": "x".repeat(2048) }),
        ..row("t", "c", 5)
    };
    let refused = ledger.checkpoint_save(&big, 2, 1 << 10);
    assert!(
        matches!(refused, Err(CheckpointError::TooLarge { bound: 1024, .. })),
        "{refused:?}"
    );
    let kept = ledger.checkpoint_load("t", "c")?.ok_or("row c is gone")?;
    assert_eq!(
        kept.at("/step")?,
        &json!(0),
        "a refused write keeps the row before it"
    );
    Ok(())
}
