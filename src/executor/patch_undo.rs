//! The undo of a patch that did not finish (larry#640). [`super`] builds a
//! record of every file's text, mode and new digest before the first byte;
//! [`restore`] gives the folder back from that record, by digest, and is the one
//! rollback. A file someone else changed since is kept and named, never
//! overwritten, and every name is reached through held directory descriptors.

use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

use lgwks_std::fs::capability::Dir;

use super::land;
use crate::executor::edit::{self, EditError, digest_of, held, read_file};

/// A file as it was before a patch.
#[derive(Debug)]
pub(super) struct Before {
    /// Its whole text.
    pub(super) text: String,
    /// Its permission bits.
    pub(super) mode: u32,
}

/// One file a patch changes.
#[derive(Debug)]
pub(super) struct PatchedFile {
    /// The repo-relative path.
    pub(super) path: String,
    /// The file before the patch; none when the patch creates it.
    pub(super) before: Option<Before>,
    /// The BLAKE3 hex of what the patch leaves; none when it removes the file.
    pub(super) after: Option<String>,
}

/// Everything needed to give a folder back as it was before one patch.
#[derive(Debug)]
pub(super) struct PatchRecord {
    /// The record's id, a UUID version 7: it also names the patch's temporary
    /// files.
    pub(super) id: String,
    /// The folder the patch writes in, named whole.
    pub(super) root: PathBuf,
    /// The files it changes, in write order.
    pub(super) files: Vec<PatchedFile>,
    /// The folders it makes, a parent before its children.
    pub(super) folders: Vec<String>,
}

/// Puts `before` back at `name` of the held `directory`, under the mode it had.
#[cfg(unix)]
fn rewrite(
    directory: &Dir,
    name: &str,
    temporary: &str,
    before: &Before,
    creating: bool,
) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = std::fs::Permissions::from_mode(before.mode);
    land(
        directory,
        name,
        temporary,
        &before.text,
        Some(mode),
        creating,
    )
    .map(drop)
}

/// No mode to give back here, so the file is kept, never rewritten under another.
#[cfg(not(unix))]
fn rewrite(
    _directory: &Dir,
    _name: &str,
    _temporary: &str,
    _before: &Before,
    _creating: bool,
) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// The permission bits of `file`, as the record keeps them.
#[cfg(unix)]
pub(super) fn mode_of(file: &File) -> io::Result<u32> {
    use std::os::unix::fs::PermissionsExt as _;

    Ok(file.metadata()?.permissions().mode())
}

/// No mode to record here, so a patch that rewrites a file is refused.
#[cfg(not(unix))]
pub(super) fn mode_of(_file: &File) -> io::Result<u32> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Syncs the folder itself, so a name added or removed in it is on disk.
#[cfg(unix)]
pub(super) fn sync_folder(directory: &Dir) -> io::Result<()> {
    rustix::fs::fsync(directory.as_fd()).map_err(io::Error::from)
}

/// A folder cannot be synced here, so a write is refused, never half durable.
#[cfg(not(unix))]
pub(super) fn sync_folder(_directory: &Dir) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Removes the empty folder `name` of the held `directory`.
#[cfg(unix)]
fn remove_folder(directory: &Dir, name: &str) -> io::Result<()> {
    use rustix::fs::{AtFlags, unlinkat};

    unlinkat(directory.as_fd(), name, AtFlags::REMOVEDIR).map_err(io::Error::from)
}

/// A folder is not removed beneath a held one here.
#[cfg(not(unix))]
fn remove_folder(_directory: &Dir, _name: &str) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// The temporary file of write `seq` of the patch `id`.
pub(super) fn temporary(id: &str, seq: usize) -> String {
    format!(".larry-patch-{id}.{seq}.tmp")
}

/// What an undo could not give back.
#[derive(Debug, Default)]
pub(super) struct Rollback {
    /// The files and folders that stayed as they are.
    pub(super) left: Vec<String>,
}

impl Rollback {
    /// Notes that `path` stayed.
    fn stayed(&mut self, path: &str) {
        self.left.push(path.to_owned());
    }
}

/// Whether every folder on the way to `path` under `root` is a real folder: one
/// gone, or swapped for a link or a file, holds nothing an undo may touch.
fn reachable(root: &Path, path: &str) -> io::Result<bool> {
    let mut at = root.to_path_buf();
    for part in Path::new(path)
        .parent()
        .into_iter()
        .flat_map(Path::components)
    {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(found) => {
                if !found.is_dir() {
                    return Ok(false);
                }
            }
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(cause) => return Err(cause),
        }
    }
    Ok(true)
}

/// The folder holding `path` under `root`, reached through no symlink, and the
/// name of `path` in it.
pub(super) fn within<'path>(root: &Path, path: &'path str) -> io::Result<(Dir, &'path str)> {
    let unnameable = || io::Error::from(io::ErrorKind::InvalidFilename);
    let relative = Path::new(path);
    let mut directory = Dir::open(root)?;
    for part in relative.parent().into_iter().flat_map(Path::components) {
        let Component::Normal(folder) = part else {
            return Err(unnameable());
        };
        directory = directory.open_subdir(folder.to_str().ok_or_else(unnameable)?)?;
    }
    let name = relative.file_name().and_then(std::ffi::OsStr::to_str);
    Ok((directory, name.ok_or_else(unnameable)?))
}

/// The digest of `path` under `root` as it is now, `None` when nothing is there.
fn digest_now(root: &Path, path: &str) -> Result<Option<String>, EditError> {
    match read_file(root, path) {
        Ok(view) => Ok(Some(view.digest)),
        Err(EditError::Io { cause, .. }) if cause.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(refused) => Err(refused),
    }
}

/// Gives `file` back as it was: `false` when someone else has written it since.
fn put_back(root: &Path, file: &PatchedFile, temporary: &str) -> Result<bool, EditError> {
    let path = file.path.as_str();
    let found = digest_now(root, path)?;
    if found == file.before.as_ref().map(|before| digest_of(&before.text)) {
        return Ok(true);
    }
    if found != file.after {
        return Ok(false);
    }
    // Held from the check to the replacement, as an edit is (CWE-367).
    let _held = match file.after {
        Some(ref after) => Some(held(root, path, after, &mut |_| Ok(()))?),
        None => None,
    };
    let io_fault = |cause| edit::io_fault(path, cause);
    let (directory, name) = within(root, path).map_err(io_fault)?;
    match file.before {
        // A removed file is linked back, so one that appeared is never replaced.
        Some(ref before) => {
            let creating = file.after.is_none();
            rewrite(&directory, name, temporary, before, creating).map_err(io_fault)?;
        }
        None => {
            directory.remove_file(name).map_err(io_fault)?;
            sync_folder(&directory).map_err(io_fault)?;
        }
    }
    Ok(true)
}

/// Removes the temporary of write `seq`, when a failure left one.
fn sweep(root: &Path, path: &str, temporary: &str) -> io::Result<()> {
    if !reachable(root, path)? {
        return Ok(());
    }
    let (directory, _) = within(root, path)?;
    match directory.remove_file(temporary) {
        Err(cause) if cause.kind() != io::ErrorKind::NotFound => Err(cause),
        _ => Ok(()),
    }
}

/// Removes the folder `path` the patch made, when it is empty: one that holds
/// something, or is no folder any more, is someone's and stays.
fn unmake(root: &Path, path: &str) -> io::Result<()> {
    if !reachable(root, path)? {
        return Ok(());
    }
    match std::fs::symlink_metadata(root.join(path)) {
        Ok(found) => {
            if !found.is_dir() {
                return Ok(());
            }
        }
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(cause) => return Err(cause),
    }
    let (directory, name) = within(root, path)?;
    match remove_folder(&directory, name) {
        Err(cause) if cause.kind() != io::ErrorKind::DirectoryNotEmpty => Err(cause),
        _ => Ok(()),
    }
}

/// Undoes `record`, whose first `landed` writes happened: those that cannot be
/// given back are named. Write `landed` is the one that failed, so it is
/// reverted only where its new text is on disk, and no later write ever began.
pub(super) fn restore(record: &PatchRecord, landed: usize) -> Rollback {
    let mut rollback = Rollback::default();
    let root = record.root.as_path();
    // A folder that is gone, as a swept session copy is, has nothing to give back.
    if matches!(root.try_exists(), Ok(false)) {
        return rollback;
    }
    for (seq, file) in record.files.iter().enumerate().rev() {
        let temporary = temporary(&record.id, seq);
        if sweep(root, &file.path, &temporary).is_err() {
            rollback.stayed(&temporary);
        }
        if seq > landed {
            continue;
        }
        match put_back(root, file, &temporary) {
            Ok(given_back) => {
                if !given_back && seq < landed {
                    rollback.stayed(&file.path);
                }
            }
            Err(_) => rollback.stayed(&file.path),
        }
    }
    for folder in record.folders.iter().rev() {
        if unmake(root, folder).is_err() {
            rollback.stayed(folder);
        }
    }
    rollback
}
