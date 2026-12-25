// The one rule for where a test scratch directory sits and how far a test git call may look
// (larry#577, larry#595). `support/temp_dir.rs` and the crate's `executor::sim_tree` both include
// this file by `#[path]`, so the rule has one owner. Plain comments, so the file is items only.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where Linux keeps the file system in memory that every user shares (shm_overview(7)).
const MEMORY: &str = "/dev/shm";

/// The smallest sized mount a scratch is made in, in KiB: a container's 64 MiB would fill.
const MEMORY_FLOOR_KIB: u64 = 1 << 20;

/// The shared scratch directory that stays on disk: `/var/tmp` (FHS 3.0, 5.15), and on Windows the
/// `Temp` of the system's own directory, where every account may make a folder.
pub(crate) fn shared_base() -> io::Result<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("SystemRoot")
            .map(|root| PathBuf::from(root).join("Temp"))
            .ok_or_else(|| io::Error::other("SystemRoot names no system directory"));
    }
    Ok(PathBuf::from("/var/tmp"))
}

/// Makes the scratch directory `path`, whose name must be free. On Windows it is the user's alone,
/// as a state directory must be (larry#1068): what a temp dir hands down names more accounts.
pub(crate) fn create_scratch(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let made = lgwks_std::fs::private::create_dir(path).map_err(io::Error::from);
    #[cfg(not(windows))]
    let made = fs::create_dir(path);
    made
}

/// The directory a scratch is made in: the configured temp dir, unless a scratch there would not
/// stand alone. Two places are left for [`shared_base`]: on Linux a plain directory, which the
/// confinement lists (larry#577), and anywhere inside a git checkout, which every git call in a
/// scratch would climb to (larry#595).
/// A default temp dir then gives way to memory where [`memory_base`] can (larry#789).
/// A temp dir or mount table that cannot be read is the caller's error.
pub(crate) fn guard_base(configured: PathBuf) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    let plain = {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(&configured)?.permissions().mode() & 0o1002 != 0o1002
    };
    #[cfg(not(target_os = "linux"))]
    let plain = false;
    if plain || in_checkout(&configured)? {
        return shared_base();
    }
    let mounts = if cfg!(target_os = "linux") {
        fs::read_to_string("/proc/mounts")?
    } else {
        String::new()
    };
    Ok(memory_base(configured, &mounts))
}

/// [`MEMORY`] in place of `configured` when that is the `/tmp` nobody chose and the mount table
/// `mounts` holds a scratch there, else `configured`. No test cuts the power and `kill -9` keeps
/// what a program wrote on any file system, so a scratch on disk only bought a sync no assertion
/// reads (larry#789).
pub(crate) fn memory_base(configured: PathBuf, mounts: &str) -> PathBuf {
    if configured == Path::new("/tmp") && memory_holds_scratch(mounts) {
        PathBuf::from(MEMORY)
    } else {
        configured
    }
}

/// Whether the last file system `mounts` (the lines of `/proc/mounts`, proc(5)) puts at
/// [`MEMORY`] is a writable tmpfs a program can run from, unsized (half the memory, tmpfs(5))
/// or sized at the floor or more. A size this cannot read is refused.
fn memory_holds_scratch(mounts: &str) -> bool {
    let top = mounts.lines().rev().find_map(|line| {
        let mut fields = line.split_ascii_whitespace().skip(1);
        (fields.next() == Some(MEMORY)).then(|| (fields.next(), fields.next()))
    });
    let Some((Some("tmpfs"), Some(options))) = top else {
        return false;
    };
    options.split(',').all(|option| match option {
        "ro" | "noexec" => false,
        _ => option.strip_prefix("size=").is_none_or(|size| {
            size.strip_suffix('k')
                .and_then(|kib| kib.parse::<u64>().ok())
                .is_some_and(|kib| kib >= MEMORY_FLOOR_KIB)
        }),
    })
}

/// Whether `dir`, resolved, or a directory above it holds a `.git` entry: a repository's
/// directory, or the file a linked worktree holds.
fn in_checkout(dir: &Path) -> io::Result<bool> {
    for above in fs::canonicalize(dir)?.ancestors() {
        if above.join(".git").try_exists()? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Bounds the test git call `command`, which runs in `dir`: git never climbs from `dir` into its
/// parent, so no repository above a scratch is seen (git(1), `GIT_CEILING_DIRECTORIES`). A `dir`
/// with no parent has nothing above it.
pub(crate) fn bound_git(command: &mut Command, dir: &Path) {
    if let Some(parent) = dir.parent() {
        command.env("GIT_CEILING_DIRECTORIES", parent);
    }
}

/// The sibling directory of a guarded state tree that holds its journal key file
/// (larry#913): beside the state directory, never inside it, because the state
/// directory's writer must not hold the key (larry#487), and under the guard's
/// own name, so the guard that removes the tree removes the key tree with it.
/// A state tree with no name of its own keeps no sibling.
pub(crate) fn key_sidecar(state: &Path) -> Option<PathBuf> {
    let name = state.file_name()?;
    let parent = state.parent()?;
    Some(parent.join(format!("{}.host-key", name.to_string_lossy())))
}

/// Removes the key tree beside a guarded state tree. A tree already gone is
/// clean; any other failure is the caller's to name, so no key tree is dropped
/// in silence.
pub(crate) fn remove_key_sidecar(state: &Path) -> io::Result<()> {
    let Some(sidecar) = key_sidecar(state) else {
        return Ok(());
    };
    match fs::remove_dir_all(&sidecar) {
        Ok(()) => Ok(()),
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(cause) => Err(cause),
    }
}
