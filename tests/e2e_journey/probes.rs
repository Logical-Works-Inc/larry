//! What a journey reads from outside the frame while it runs: the session copies under the
//! state directory and whether a process is still alive.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::pty::Journey;
use super::pty::deadline::await_event;

/// Every `tree` copy under the live workspace trees.
pub(super) fn tree_copies(workspaces: &Path) -> Vec<PathBuf> {
    let trees = std::fs::read_dir(workspaces)
        .into_iter()
        .flatten()
        .flatten();
    trees.map(|entry| entry.path().join("tree")).collect()
}

/// The first non-empty trimmed text of `name` (empty reads flaked on Linux, PR #251).
pub(super) fn await_tree_text(workspaces: &Path, name: &str, what: &str) -> Journey<String> {
    await_event(what, || {
        Ok(tree_copies(workspaces)
            .into_iter()
            .filter_map(|tree| std::fs::read_to_string(tree.join(name)).ok())
            .map(|text| text.trim().to_owned())
            .find(|text| !text.is_empty()))
    })
}

/// Asserts `pid` names no live process: the `role` died with its group, not alone.
pub(super) fn assert_group_gone(pid: &str, role: &str) -> Journey {
    let probe = Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()?;
    assert!(!probe.success(), "{role} {pid} outlived its group");
    Ok(())
}
