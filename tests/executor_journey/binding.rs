//! A repository path with no identity (larry#496): the shipped `larry exec` refuses it on one
//! typed line and writes nothing for it.
//!
//! Source: CWE-59 (link following) and `realpath(3)` (`ENOENT` for a link that leads nowhere).
//! Requirement proved: a path that cannot be resolved is never cloned, journaled or run by its
//! spelling.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::Path;

use crate::exec_cli::{TempDir, TestResult, assert_refused, fixture, run_exec, task_json};

/// How many entries `directory` holds; one that was never made holds none.
fn entries(directory: &Path) -> io::Result<usize> {
    match fs::read_dir(directory) {
        Ok(listed) => Ok(listed.count()),
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(cause) => Err(cause),
    }
}

#[test]
fn a_repo_reached_through_a_dangling_link_is_one_typed_line_and_writes_nothing() -> TestResult {
    let (state, origin) = fixture()?;
    let scratch = TempDir::new()?;
    let link = scratch.path().join("repo");
    symlink(origin.path().join("nowhere"), &link)?;
    let marker = scratch.path().join("ran");
    let command = format!(r#"[["touch","{}"]]"#, marker.display());
    for repo in [link.clone(), link.join("inner")] {
        let output = run_exec(state.path(), &task_json(&repo, "HEAD", &command), None)?;
        assert_refused(&output, "exec repository path could not be read");
        assert!(output.stdout.is_empty(), "{repo:?}: no report is printed");
        for written in ["ws", "journals"] {
            assert_eq!(
                entries(&state.path().join(written))?,
                0,
                "{repo:?}: nothing under {written}"
            );
        }
        assert!(!marker.exists(), "{repo:?}: the command never ran");
    }
    Ok(())
}
