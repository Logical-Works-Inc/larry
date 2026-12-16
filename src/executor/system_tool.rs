//! The system tools Larry runs itself, the confinement wrappers and the gate shell, found on
//! Larry's own `PATH` (larry#1032, CWE-427). A tool counts only when its name, as written and as
//! resolved, passes through nothing but root-owned directories no one else may write: a relative
//! entry resolves inside the model's tree, and a user link or directory anywhere on the way is a
//! name the model could swap between the check and the launch (CWE-367).

use std::ffi::OsStr;
use std::path::{Component, Path};

/// The system tool `tool` as Larry runs it: the first file of that name [`installed_on`] Larry's
/// own `PATH`, as text.
pub(super) fn installed(tool: &str) -> Option<String> {
    installed_on(tool, &std::env::var_os("PATH")?)
}

/// The first executable file named `tool` in an absolute entry of `path` with no `.` or `..`, whose
/// name as written and as resolved is [`system_owned`] throughout. A path that is not UTF-8, which
/// no argv word can hold, is skipped. The name found is kept, not the resolved one, so a
/// multi-call binary still reads its own argv0.
pub(super) fn installed_on(tool: &str, path: &OsStr) -> Option<String> {
    std::env::split_paths(path)
        .map(|entry| entry.join(tool))
        .filter(|candidate| {
            candidate.is_absolute()
                && candidate
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
                && system_owned(candidate)
                && matches!(
                    std::fs::canonicalize(candidate)
                        .map(|target| executable(&target) && system_owned(&target)),
                    Ok(true)
                )
        })
        .find_map(|candidate| candidate.to_str().map(str::to_owned))
}

/// Whether root owns `path` and every directory above it, and no one else may write any of them,
/// as with the system's own `/usr/bin`. A link's own mode means nothing, so a link counts by its
/// owner alone; what it names is judged once resolved.
#[cfg(unix)]
fn system_owned(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    path.ancestors().all(|step| {
        matches!(
            std::fs::symlink_metadata(step).map(|meta| root_only(
                meta.uid(),
                meta.mode(),
                meta.is_symlink()
            )),
            Ok(true)
        )
    })
}

/// Whether an entry owned by `uid` with `mode` is one only root may change: root owns it and, a
/// link aside, neither its group nor any other user may write it (sim_system_tool).
#[cfg(unix)]
const fn root_only(uid: u32, mode: u32, link: bool) -> bool {
    uid == 0 && (link || mode & 0o022 == 0)
}

/// Whether `path` is a file someone may execute, so a data file ahead on `PATH` never shadows the
/// tool behind it.
#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    matches!(
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0),
        Ok(true)
    )
}

/// No path is system owned where Larry cannot read an owner, so nothing is trusted.
#[cfg(not(unix))]
fn system_owned(_path: &Path) -> bool {
    false
}

/// No file is known executable where Larry cannot read a mode.
#[cfg(not(unix))]
fn executable(_path: &Path) -> bool {
    false
}

/// The owner and mode rule over every combination an unprivileged test cannot build on disk.
#[cfg(all(test, unix))]
#[path = "sim_system_tool.rs"]
mod sim;
