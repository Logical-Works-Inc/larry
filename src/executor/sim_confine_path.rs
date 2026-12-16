//! Where Larry finds the wrappers it runs (larry#1032, CWE-427): a relative `PATH` entry
//! resolves inside the model's tree and a world-writable one is where an earlier command could
//! plant a wrapper, so neither ever supplies one, even ahead of the system's.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use super::{SANDBOX_EXEC, SETPRIV, SETSID, SIM_PATH, TestResult, installed, installed_on};
use crate::executor::sim_tree::scratch;

/// A system tool comes only from a directory root owns and only root may write: every tool
/// planted in a world-writable directory, named relatively or absolutely ahead of the system's
/// own, is passed over.
#[test]
fn a_relative_path_entry_never_supplies_a_confinement_tool() -> TestResult {
    let root = scratch("installed")?;
    let planted = root.join("planted");
    std::fs::create_dir(&planted)?;
    let tools = [SETSID, SETPRIV, SANDBOX_EXEC, "sh", "dash"];
    for tool in tools {
        let file = planted.join(tool);
        std::fs::write(&file, b"#!/bin/sh\nexit 0\n")?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o777))?;
    let ahead = [
        format!("planted:{SIM_PATH}"),
        format!(".:{SIM_PATH}"),
        format!(":{SIM_PATH}"),
        format!("{}:{SIM_PATH}", planted.display()),
    ];
    for path in &ahead {
        for tool in tools {
            if let Some(found) = installed_on(tool, OsStr::new(path)) {
                assert!(
                    Path::new(&found).is_absolute() && !Path::new(&found).starts_with(&planted),
                    "{path}: {tool} came from {found}"
                );
            }
        }
    }
    let sh = installed_on("sh", OsStr::new(SIM_PATH)).ok_or("the system sh")?;
    assert!(
        Path::new(&sh).is_absolute(),
        "the system sh runs by its path: {sh}"
    );
    assert!(
        installed("sh").is_some(),
        "Larry's own PATH holds a system sh"
    );
    Ok(())
}
