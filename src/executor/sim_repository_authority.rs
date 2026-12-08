//! Which repository a door may clone (larry#207, ADR 0115): the outside and state paths are
//! refused before a workspace is made, a remote door reads its tenant's durable policy, and a
//! tenant's repository roots stop at their bound. Sources: CWE-22, CWE-863.

use std::collections::BTreeSet;
use std::path::Path;

use crate::contracts::authority::Scope;
use lgwks_std::json::json;

use super::sim_tree::{Origin, Shape, origin, scratch, settings};
use super::{ExecError, Ledger, Settings, Task, execute};
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), SimError>;

fn task(repo: &Path) -> Result<Task, SimError> {
    let document = json!({
        "repo": repo.to_string_lossy(),
        "base": "HEAD",
        "acceptance": [["true"]]
    });
    Ok(Task::parse(document.to_string().as_bytes()).map_err(ExecError::Task)?)
}

fn remote_settings(state: &Path) -> Result<Settings, SimError> {
    let state = state.to_string_lossy().into_owned();
    let path = std::env::var("PATH")?;
    let key = crate::executor::sim_tree::key_file(Path::new(&state))?
        .display()
        .to_string();
    Ok(Settings::remote_from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "PATH" => Some(path.clone()),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        _ => None,
    })?)
}

/// The real executor rejects the outside and state paths before workspace creation.
#[test]
fn sim_executor_authorizes_canonical_repositories_before_clone() -> TestResult {
    let state = scratch("issue207-state")?;
    let root = scratch("issue207-root")?;
    let local = settings(&state, Some("file.read,process.spawn"))?;
    let Origin {
        dir: repository, ..
    } = origin(&local, &root, 1, Shape::Git)?;
    let outside = scratch("issue207-outside")?;
    let valid = task(&repository)?;
    assert!(execute(&valid, &local)?.accepted());
    let outside_task = task(&outside)?;
    assert!(matches!(
        execute(&outside_task, &local),
        Err(ExecError::RepoNotAllowed { .. })
    ));
    std::fs::create_dir_all(state.join("ws"))?;
    let state_task = task(&state.join("ws"))?;
    assert!(matches!(
        execute(&state_task, &local),
        Err(ExecError::RepoInsideState { .. })
    ));
    assert!(state.join("ws").read_dir()?.next().is_none());
    Ok(())
}

/// Remote settings read each tenant's durable policy, so equal tasks do not share authority.
#[test]
fn sim_remote_tenant_policies_do_not_cross() -> TestResult {
    let state_a = scratch("issue207-a")?;
    let state_b = scratch("issue207-b")?;
    let root = scratch("issue207-shared")?;
    let local = settings(&state_a, Some("file.read,process.spawn"))?;
    let Origin {
        dir: repository, ..
    } = origin(&local, &root, 2, Shape::Git)?;
    let allowed = [Scope::FileRead, Scope::ProcessSpawn]
        .into_iter()
        .collect::<BTreeSet<_>>();
    let ledger_a = Ledger::open(&state_a)?;
    ledger_a.set_tenant_policy(local.tenant_text(), &allowed)?;
    let remote_b = remote_settings(&state_b)?;
    let ledger_b = Ledger::open(&state_b)?;
    ledger_b.set_tenant_repo_root(remote_b.tenant_text(), &root)?;
    ledger_b.set_tenant_policy(remote_b.tenant_text(), &BTreeSet::new())?;
    let same = task(&repository)?;
    let first = execute(&same, &remote_settings(&state_a)?)?;
    let second = execute(&same, &remote_b)?;
    assert!(first.accepted(), "the allowed tenant runs the task");
    assert!(!second.accepted(), "the denied tenant runs nothing");
    Ok(())
}

/// The repository-root bound is inclusive at its last valid row and refuses the next
/// distinct canonical root without writing it.
#[test]
fn a_tenant_repository_root_cap_refuses_the_next_root() -> TestResult {
    let state = scratch("issue207-cap-state")?;
    let roots = scratch("issue207-cap-roots")?;
    let ledger = Ledger::open(&state)?;
    for index in 0..64_usize {
        let root = roots.join(format!("root-{index}"));
        std::fs::create_dir_all(&root)?;
        ledger.set_tenant_repo_root("tenant", &root)?;
    }
    let extra = roots.join("root-extra");
    std::fs::create_dir_all(&extra)?;
    assert!(matches!(
        ledger.set_tenant_repo_root("tenant", &extra),
        Err(ExecError::RepoRootLimit { limit: 64 })
    ));
    Ok(())
}
