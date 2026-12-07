//! The journal key file every test child of the shipped binary names
//! (larry#913): a start beside a state directory puts its adoption mark beside
//! the key file, so a child that names no `LARRY_JOURNAL_KEY_FILE` reads and
//! marks the operator's real `~/.config/larry`. Every builder of a `larry`
//! child names one here, beside the state directory, inside the guard's own
//! tree; the guard removes it when the tree drops, by the same name its own
//! `scratch_base` derives, which the two guard tests hold to this path. The
//! product mints the key itself on the first start, owner-only and
//! race-safe, so the support names only the path; in-crate sims keep fixed
//! keys through `executor::sim_tree::key_file` instead.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The variable naming the key file, as `src/executor/journal_key.rs` reads it.
pub(crate) const KEY_VARIABLE: &str = "LARRY_JOURNAL_KEY_FILE";

/// The sibling directory of a guarded state tree that holds its journal key
/// file: beside the state directory, never inside it, because the state
/// directory's writer must not hold the key (larry#487).
pub(crate) fn key_sidecar(state: &Path) -> io::Result<PathBuf> {
    let name = state
        .file_name()
        .ok_or_else(|| io::Error::other("a state tree with no name holds no key file beside it"))?;
    let parent = state.parent().ok_or_else(|| {
        io::Error::other("a state tree with no parent holds no key file beside it")
    })?;
    Ok(parent.join(format!("{}.host-key", name.to_string_lossy())))
}

/// The journal key file a start beside the guarded state tree `state` names
/// (larry#913): the path beside the tree. The product's first start mints the
/// key there, owner-only, and a later start reuses it; the file is never made
/// here, so naming a key for a state directory that is refused creates
/// nothing. Removed when the guard drops. A key file the tree cannot hold is
/// the caller's error.
pub(crate) fn ensure_key_file(state: &Path) -> io::Result<PathBuf> {
    Ok(key_sidecar(state)?.join("journal.key"))
}

/// Names the key file beside the state directory in `command` when `env`
/// gives it a state directory and names no key file of its own: the one call
/// every `larry` child builder shares, so no child reads the operator's real
/// home (larry#913).
pub(crate) fn keyed_command<V: AsRef<OsStr>>(
    command: &mut Command,
    env: &[(&str, V)],
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some((name, file)) = keyed_env(env)? {
        command.env(name, file.as_os_str());
    }
    Ok(())
}

/// The key file a `larry` child names when `env` gives it a state directory and
/// names no key file of its own: beside that state directory, minted by the
/// product's first start and removed when the state tree's guard drops. A child
/// that names no state directory, or already names a key file, takes nothing.
pub(crate) fn keyed_env<V: AsRef<OsStr>>(
    env: &[(&str, V)],
) -> Result<Option<(&'static str, PathBuf)>, Box<dyn std::error::Error>> {
    let named = env.iter().any(|entry| entry.0 == KEY_VARIABLE);
    let state = env
        .iter()
        .find(|entry| entry.0 == "LARRY_STATE_DIR")
        .map(|entry| PathBuf::from(entry.1.as_ref()));
    match (named, state) {
        (true, _) | (false, None) => Ok(None),
        (false, Some(state)) => Ok(Some((KEY_VARIABLE, ensure_key_file(&state)?))),
    }
}
