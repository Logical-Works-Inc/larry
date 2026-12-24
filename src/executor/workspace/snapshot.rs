//! The workspace of a terminal session (larry#243, ADR 0046): a bounded copy of the
//! files the person sees in their folder, committed as a base inside the workspace
//! and never in the folder, and the way a verified change goes back.
//!
//! A git folder is listed by `git ls-files --cached --others --exclude-standard`, so
//! the copy is the working state (uncommitted edits, untracked files, files deleted
//! on disk) without the ignored build output; any other folder is walked. A symlink
//! is copied as a symlink and never followed, a `.git` entry is never copied, an entry
//! under another name that can open `.git` is left out and told (larry#1071), and
//! every listed path is checked to stay beneath the folder. The copy is bounded by
//! files, bytes, directory depth and listing size, and a folder past a bound is
//! refused with [`ExecError::SnapshotTooLarge`] while the half-built workspace is
//! removed. Apply is `git apply` of the sealed diff (the whole change spilled beside the
//! workspace when the kept text is cut, ADR 0251), run only when its BLAKE3 digest still matches, under `GIT_CEILING_DIRECTORIES` so a folder
//! inside some other repository is patched as a folder. Source: git-ls-files(1),
//! git-apply(1) and CWE-59 (a link followed out of a tree).

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use lgwks_macros::Error;

use super::{CHANGE_FILE, Diff, ExecError, Git, Workspace, flag, spawn_error};
use crate::executor::AuthorFault;
use crate::executor::author::checked_target;
use crate::executor::command::clip;
use crate::executor::dotgit::reaches_git;
use crate::executor::private_tree;

/// Most entries (files and links) one snapshot copies.
pub(crate) const MAX_FILES: usize = 20_000;

/// Most bytes of file content one snapshot copies (256 MiB).
pub(crate) const MAX_BYTES: u64 = 268_435_456;

/// Most bytes of `git ls-files` output read (8 MiB): past it the folder is refused.
const MAX_LISTING_BYTES: u64 = 8_388_608;

/// Deepest directory nesting one snapshot walks.
const MAX_DEPTH: usize = 64;

/// Most files the review summary names; the rest are counted.
const SUMMARY_FILES: usize = 12;

/// Bytes of git's refusal kept in an apply fault.
const FAULT_BYTES: usize = 512;

/// What a diff header line says happened to a file, first match wins.
const KINDS: [(&str, &str); 4] = [
    ("new file mode 120000", "link"),
    ("new file mode", "new"),
    ("deleted file mode", "deleted"),
    ("rename from", "renamed"),
];

/// The settings of the base commit: an identity, and no signing, hooks of maintenance.
const BASE_CONFIG: [&str; 5] = [
    "user.name=larry",
    "user.email=larry@localhost.invalid",
    "commit.gpgsign=false",
    "maintenance.auto=false",
    "gc.auto=0",
];

/// The settings of every git call inside the person's folder, as [`guarded`] puts them.
const GUARDS: [&str; 3] = [
    "core.fsmonitor=false",
    "core.protectHFS=true",
    "core.protectNTFS=true",
];

/// The bounds of one snapshot.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Most entries copied.
    files: usize,
    /// Most content bytes copied.
    bytes: u64,
    /// Deepest directory level walked.
    depth: usize,
}

impl Limits {
    /// The bounds every session runs under.
    pub(crate) const STANDARD: Self = Self {
        files: MAX_FILES,
        bytes: MAX_BYTES,
        depth: MAX_DEPTH,
    };
}

/// What one snapshot copied, for the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) struct Copied {
    /// Entries copied, files and symlinks.
    pub(crate) files: usize,
    /// Content bytes copied.
    pub(crate) bytes: u64,
}

/// Why a verified change did not go back into the folder.
#[derive(Debug, Error)]
#[non_exhaustive]
pub(crate) enum ApplyFault {
    /// The diff was cut at its bound and the whole change is no longer kept beside it.
    #[error("the change is over 1 MiB and its whole is no longer kept")]
    Truncated,
    /// The diff's bytes no longer hash to the digest it was sealed with.
    #[error("the change no longer matches its digest")]
    DigestMismatch,
    /// The patch file or git could not be written or started.
    #[error("the change could not be handed to git: {0}")]
    Io(#[source] io::Error),
    /// git refused the patch; the folder is unchanged.
    #[error("git refused the change: {detail}")]
    Git {
        /// Git's refusal, clipped.
        detail: String,
    },
}

/// `arguments` behind the overrides every git call inside the person's folder takes: that
/// folder's own config never names a program git runs (`core.fsmonitor`), a name that can open
/// `.git` on some file system is refused whatever that config and this platform say (larry#1071),
/// and the system config is not read (`Git::command`). The folder is untrusted input to Larry.
fn guarded<'a>(arguments: &[&'a OsStr]) -> Vec<&'a OsStr> {
    let mut full: Vec<&OsStr> = GUARDS
        .into_iter()
        .flat_map(|setting| [OsStr::new("-c"), OsStr::new(setting)])
        .collect();
    full.extend_from_slice(arguments);
    full
}

/// `text` with every control character and bidirectional formatting mark made `?`, so a
/// file name cannot rewrite the line a person reads it in.
fn plain(text: &str) -> String {
    text.chars()
        .map(|character| {
            let bidi = matches!(
                character,
                '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            );
            if character.is_control() || bidi {
                '?'
            } else {
                character
            }
        })
        .collect()
}

/// The refusal for a folder past a count `limit` of `what`.
fn too_many(what: &'static str, limit: usize) -> ExecError {
    match u64::try_from(limit) {
        Ok(limit) => ExecError::SnapshotTooLarge { what, limit },
        Err(cause) => ExecError::Workspace(io::Error::other(cause)),
    }
}

/// Kills and reaps a child whose output is no longer wanted, then returns `error`, or the
/// failure that names both when the child could not be ended.
fn abandon(child: &mut std::process::Child, error: ExecError) -> ExecError {
    let failed = match child.kill() {
        Err(fault) => Some(("the listing child could not be killed", fault)),
        Ok(()) => child
            .wait()
            .err()
            .map(|fault| ("the listing child could not be reaped", fault)),
    };
    match failed {
        Some((step, fault)) => ExecError::cleanup(error, step, ExecError::Reap(fault)),
        None => error,
    }
}

/// The `ls-files` flags that name every file the person sees.
const SEEN: [&str; 3] = ["--cached", "--others", "--exclude-standard"];

/// The `ls-files` flags that name the files git tracks.
const TRACKED: [&str; 1] = ["--cached"];

/// Every entry of the folder `origin` a copy may hold, relative and sorted, and apart from them
/// the entries whose names can open `.git` on some file system: a copy of one could land in the
/// workspace's `.git`, and a change to one in the person's, so neither is made (larry#1071).
fn listing(
    git: &Git<'_>,
    origin: &Path,
    limits: Limits,
    which: &[&str],
) -> Result<Listed, ExecError> {
    let mut withheld = Vec::new();
    let mut entries = found(git, origin, limits, which)?;
    entries.retain(|path| match git_entry(path) {
        Some(entry) => {
            withheld.push(entry);
            false
        }
        None => true,
    });
    withheld.dedup();
    Ok(Listed { entries, withheld })
}

/// What [`listing`] found.
struct Listed {
    /// The entries to copy, relative and sorted.
    entries: Vec<PathBuf>,
    /// The entries left out, each once: the path as far as the name that can open `.git`.
    withheld: Vec<PathBuf>,
}

/// `path` as far as its first name that can open `.git`, `None` when none can.
fn git_entry(path: &Path) -> Option<PathBuf> {
    let mut entry = PathBuf::new();
    path.components()
        .any(|part| {
            entry.push(part);
            reaches_git(part.as_os_str())
        })
        .then_some(entry)
}

/// Every entry of the folder `origin`, relative and sorted: git's listing of `which` when
/// `origin` is a git work tree, else a walk.
fn found(
    git: &Git<'_>,
    origin: &Path,
    limits: Limits,
    which: &[&str],
) -> Result<Vec<PathBuf>, ExecError> {
    let probe = git.output(
        Some(origin),
        &guarded(&[OsStr::new("rev-parse"), OsStr::new("--is-inside-work-tree")]),
    )?;
    if !probe.status.success() {
        // Only a folder that is no repository at all is walked; a repository git cannot
        // read is refused, since a walk would copy the build output its ignore rules hide.
        // A `.git` that git cannot read (a damaged HEAD says "not a git repository" too)
        // still marks a repository: only a folder with none above it is walked.
        let detail = String::from_utf8_lossy(&probe.stderr).trim().to_owned();
        let resolved = std::fs::canonicalize(origin).map_err(ExecError::Workspace)?;
        if detail.contains("not a git repository")
            && !resolved.ancestors().any(|dir| dir.join(".git").exists())
        {
            return walk(origin, limits);
        }
        return Err(ExecError::Git {
            step: "rev-parse",
            detail,
        });
    }
    if String::from_utf8_lossy(&probe.stdout).trim() != "true" {
        return walk(origin, limits);
    }
    let mut arguments = vec![OsStr::new("ls-files"), OsStr::new("-z")];
    arguments.extend(which.iter().map(OsStr::new));
    let mut command = git.command(Some(origin), &guarded(&arguments));
    command.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(spawn_error)?;
    let Some(stdout) = child.stdout.take() else {
        return Err(abandon(
            &mut child,
            ExecError::Workspace(io::Error::other("the listing pipe was not opened")),
        ));
    };
    let mut raw = Vec::new();
    let read = stdout
        .take(MAX_LISTING_BYTES.saturating_add(1))
        .read_to_end(&mut raw);
    if let Err(cause) = read {
        return Err(abandon(&mut child, ExecError::Workspace(cause)));
    }
    let length =
        u64::try_from(raw.len()).map_err(|cause| ExecError::Workspace(io::Error::other(cause)))?;
    if length > MAX_LISTING_BYTES {
        return Err(abandon(
            &mut child,
            ExecError::SnapshotTooLarge {
                what: "bytes of file names",
                limit: MAX_LISTING_BYTES,
            },
        ));
    }
    let status = child.wait().map_err(spawn_error)?;
    if !status.success() {
        return Err(ExecError::Git {
            step: "ls-files",
            detail: String::from("git could not list the folder"),
        });
    }
    let mut found: Vec<PathBuf> = Vec::new();
    for name in raw.split(|byte| *byte == 0).filter(|name| !name.is_empty()) {
        let text = std::str::from_utf8(name).map_err(|cause| {
            ExecError::Workspace(io::Error::new(io::ErrorKind::InvalidData, cause))
        })?;
        found.push(PathBuf::from(text));
    }
    found.sort();
    found.dedup();
    if found.len() > limits.files {
        return Err(too_many("files", limits.files));
    }
    Ok(found)
}

/// Every file and symlink beneath `origin`, relative and sorted, no `.git` entry and no
/// link followed. An entry under another name that can open `.git` is named and never entered,
/// for [`listing`] to leave out. Directories are visited from an explicit stack, so depth is
/// a number and not recursion.
fn walk(origin: &Path, limits: Limits) -> Result<Vec<PathBuf>, ExecError> {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<(PathBuf, usize)> = vec![(PathBuf::new(), 0)];
    while let Some((relative, depth)) = pending.pop() {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(origin.join(&relative)).map_err(ExecError::Workspace)? {
            let entry = entry.map_err(ExecError::Workspace)?;
            let kind = entry.file_type().map_err(ExecError::Workspace)?;
            names.push((entry.file_name(), kind));
            if found.len().saturating_add(names.len()) > limits.files {
                return Err(too_many("files", limits.files));
            }
        }
        names.sort_by(|left, right| left.0.cmp(&right.0));
        for (name, kind) in names {
            if name.eq_ignore_ascii_case(".git") {
                continue;
            }
            let path = relative.join(&name);
            if reaches_git(&name) {
                found.push(path);
            } else if kind.is_dir() {
                let next = depth.saturating_add(1);
                if next > limits.depth {
                    return Err(too_many("directory levels", limits.depth));
                }
                pending.push((path, next));
            } else if copies_as_entry(kind) {
                found.push(path);
            }
            if found.len().saturating_add(pending.len()) > limits.files {
                return Err(too_many("files", limits.files));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Whether an entry of this kind is copied: a regular file or a symlink. A directory is
/// walked, not copied, and a fifo, a socket or a device has no bytes to copy. The unix file
/// types are read only where the platform has them (larry#343).
#[cfg(unix)]
fn copies_as_entry(kind: std::fs::FileType) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    kind.is_symlink()
        || !(kind.is_dir()
            || kind.is_fifo()
            || kind.is_socket()
            || kind.is_block_device()
            || kind.is_char_device())
}

/// Whether an entry of this kind is copied: a regular file or a symlink; every other kind
/// has no bytes to copy.
#[cfg(not(unix))]
fn copies_as_entry(kind: std::fs::FileType) -> bool {
    kind.is_symlink() || !kind.is_dir()
}

/// Whether `relative` stays beneath the folder it is joined to: only named components,
/// none of them one that can open `.git`.
fn stays_beneath(relative: &Path) -> bool {
    relative.components().all(|part| match part {
        Component::Normal(name) => !reaches_git(name),
        Component::Prefix(_) | Component::RootDir | Component::CurDir | Component::ParentDir => {
            false
        }
    })
}

/// Makes the symlink `to` pointing at `target`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn link(target: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, to)
}

/// A target with no symlink call here refuses a folder that holds one.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn link(_target: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this platform copies no symlink",
    ))
}

/// Copies each of `entries` from `origin` to `tree`: files with their permission bits,
/// symlinks as links. An entry missing on disk (a tracked file the person deleted) is
/// skipped, so the copy is what is there.
fn copy_entries(
    origin: &Path,
    tree: &Path,
    entries: &[PathBuf],
    limits: Limits,
) -> Result<Copied, ExecError> {
    let mut copied = Copied { files: 0, bytes: 0 };
    for relative in entries {
        if !stays_beneath(relative) {
            return Err(ExecError::Workspace(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("a listed path leaves the folder: {}", relative.display()),
            )));
        }
        // A directory above a listed path may be a link the ignore rules hide, so git lists
        // the tracked path and never the link: reading it would copy bytes from outside the
        // folder (CWE-59). Any other refusal of this walk is for the stat below to judge.
        if let Some(parent) = relative.parent()
            && let Err(
                refused @ ExecError::Author {
                    fault: AuthorFault::Symlink,
                    ..
                },
            ) = checked_target(origin, parent)
        {
            return Err(refused);
        }
        let from = origin.join(relative);
        let to = tree.join(relative);
        let meta = match std::fs::symlink_metadata(&from) {
            Ok(meta) => meta,
            // Not on disk: a file the person deleted, or one whose directory is now a file.
            Err(cause)
                if matches!(
                    cause.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(cause) => return Err(ExecError::Workspace(cause)),
        };
        // `stays_beneath` is lexical only: an untracked symlink copied before a tracked
        // file beneath its old directory name would make the write follow the link out
        // (larry#335, CWE-59). Refuse any write beneath a symlink the copy already made.
        checked_target(tree, relative)?;
        let kind = meta.file_type();
        if !copies_as_entry(kind) {
            continue;
        }
        if copied.files >= limits.files {
            return Err(too_many("files", limits.files));
        }
        // The directories above an entry count as `walk` counts them: a git listing names
        // depths no walk reaches (larry#514).
        if relative.components().count().saturating_sub(1) > limits.depth {
            return Err(too_many("directory levels", limits.depth));
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(ExecError::Workspace)?;
        }
        if kind.is_symlink() {
            let target = std::fs::read_link(&from).map_err(ExecError::Workspace)?;
            link(&target, &to).map_err(ExecError::Workspace)?;
        } else {
            let left = limits.bytes.saturating_sub(copied.bytes);
            // Judged from the stat, so a file already past the bound is never written.
            if meta.len() > left {
                return Err(past_bytes(limits.bytes));
            }
            let wrote = copy_file(&from, &to, left, limits.bytes)?;
            copied.bytes = copied.bytes.saturating_add(wrote);
        }
        copied.files = copied.files.saturating_add(1);
    }
    Ok(copied)
}

/// The refusal for a folder holding more than `limit` bytes.
fn past_bytes(limit: u64) -> ExecError {
    ExecError::SnapshotTooLarge {
        what: "bytes",
        limit,
    }
}

/// Copies the file `from` to `to` with its permission bits and returns the bytes written, at
/// most `left` of them; `limit` is the bound a refusal names. What opens must be a regular
/// file, so a link swapped in after the stat never makes the copy read a device.
fn copy_file(from: &Path, to: &Path, left: u64, limit: u64) -> Result<u64, ExecError> {
    let source = File::open(from).map_err(ExecError::Workspace)?;
    let opened = source.metadata().map_err(ExecError::Workspace)?;
    if !opened.is_file() {
        return Err(ExecError::Workspace(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a listed file is no regular file: {}", from.display()),
        )));
    }
    let mut copy = File::create(to).map_err(ExecError::Workspace)?;
    let wrote = copy_bounded(&source, &mut copy, left, limit)?;
    copy.set_permissions(opened.permissions())
        .map_err(ExecError::Workspace)?;
    Ok(wrote)
}

/// Streams `from` into `to`, reading no further than the one byte past `left` that proves
/// there is more: a file that grew after its stat is refused, never copied on (CWE-367,
/// CWE-400, larry#514).
fn copy_bounded<R: Read, W: Write>(
    from: R,
    to: &mut W,
    left: u64,
    limit: u64,
) -> Result<u64, ExecError> {
    let mut from = from.take(left.saturating_add(1));
    let wrote = io::copy(&mut from, to).map_err(ExecError::Workspace)?;
    if wrote > left {
        return Err(past_bytes(limit));
    }
    Ok(wrote)
}

impl Workspace {
    /// A new workspace named `task_id` holding a copy of the folder `origin`, committed
    /// as the base the session's change is measured against. The folder is only read.
    pub(crate) fn snapshot(
        state: &Path,
        origin: &Path,
        task_id: &str,
        path_env: &str,
    ) -> Result<(Workspace, Copied), ExecError> {
        Self::snapshot_within(state, origin, task_id, path_env, Limits::STANDARD)
    }

    /// [`Self::snapshot`] under `limits`.
    pub(crate) fn snapshot_within(
        state: &Path,
        origin: &Path,
        task_id: &str,
        path_env: &str,
        limits: Limits,
    ) -> Result<(Workspace, Copied), ExecError> {
        let root = private_tree(state, &["ws", task_id]).map_err(ExecError::Workspace)?;
        std::fs::create_dir_all(root.join("tmp")).map_err(ExecError::Workspace)?;
        // Built before any git call: a refused folder still leaves a directory to remove.
        let mut workspace = Workspace {
            withheld: Vec::new(),
            tree: root.join("tree"),
            git_dir: root.join("git"),
            root,
            state: state.to_path_buf(),
            path_env: path_env.to_owned(),
            faults: crate::faults::Faults::operator(Some(state)),
        };
        let separate = flag("separate-git-dir", &workspace.git_dir);
        let init = workspace.git().output(
            None,
            &[
                OsStr::new("init"),
                OsStr::new("--quiet"),
                separate.as_os_str(),
                workspace.tree.as_os_str(),
            ],
        )?;
        super::require(init, "init")?;
        let Listed { entries, withheld } = listing(&workspace.git(), origin, limits, &SEEN)?;
        workspace.withheld = withheld;
        let copied = copy_entries(origin, &workspace.tree, &entries, limits)?;
        super::require(
            workspace.bound(&[OsStr::new("add"), OsStr::new("-A")])?,
            "add",
        )?;
        let mut arguments: Vec<&OsStr> = Vec::new();
        for setting in BASE_CONFIG {
            arguments.push(OsStr::new("-c"));
            arguments.push(OsStr::new(setting));
        }
        arguments.extend([
            OsStr::new("commit"),
            OsStr::new("--quiet"),
            OsStr::new("--allow-empty"),
            OsStr::new("--message"),
            OsStr::new("base"),
        ]);
        super::require(workspace.bound(&arguments)?, "commit")?;
        Ok((workspace, copied))
    }

    /// The files of the folder `origin` a person sees: those the snapshot lists.
    pub(crate) fn seen(&self, origin: &Path) -> Result<Vec<PathBuf>, ExecError> {
        listing(&self.git(), origin, Limits::STANDARD, &SEEN).map(|listed| listed.entries)
    }

    /// The files git tracks in the folder `origin`; every file of one that is no repository.
    pub(crate) fn tracked(&self, origin: &Path) -> Result<Vec<PathBuf>, ExecError> {
        listing(&self.git(), origin, Limits::STANDARD, &TRACKED).map(|listed| listed.entries)
    }

    /// The id of the commit HEAD names now. Read once, right after the base commit and
    /// before any command runs, so a later diff is against this id and nothing a command
    /// does to HEAD can hide its change.
    pub(crate) fn head(&self) -> Result<String, ExecError> {
        let out = super::require(
            self.bound(&[
                OsStr::new("rev-parse"),
                OsStr::new("--verify"),
                OsStr::new("HEAD"),
            ])?,
            "rev-parse",
        )?;
        Ok(String::from_utf8_lossy(&out).trim().to_owned())
    }

    /// The id of the git tree the work tree holds now, everything in it staged first, so a
    /// checkpoint names the exact files its step left (larry#886). `None` when the commands
    /// removed the work tree. Staging is what the final diff does too, so it changes nothing
    /// that diff sees.
    pub(crate) fn tree_id(&self) -> Result<Option<String>, ExecError> {
        if !self.path().is_dir() {
            return Ok(None);
        }
        super::require(self.bound(&[OsStr::new("add"), OsStr::new("-A")])?, "add")?;
        let out = super::require(self.bound(&[OsStr::new("write-tree")])?, "write-tree")?;
        Ok(Some(String::from_utf8_lossy(&out).trim().to_owned()))
    }

    /// The workspace's own temporary directory, outside the work tree so a command's
    /// scratch files never enter the diff.
    pub(crate) fn scratch(&self) -> PathBuf {
        self.root.join("tmp")
    }

    /// Applies `diff`, the change this workspace's commands made, to the folder `origin`.
    /// The change must still hash to its digest: the kept text when it is whole, else the
    /// whole change spilled to [`CHANGE_FILE`] as it streamed (ADR 0251). git applies it
    /// whole, so a refusal leaves the folder as it was, and a diff already applied is
    /// refused.
    pub(crate) fn apply(&self, origin: &Path, diff: &Diff) -> Result<(), ApplyFault> {
        let patch = if diff.truncated {
            let whole = self.root.join(CHANGE_FILE);
            let file = match File::open(&whole) {
                Ok(file) => file,
                Err(cause) if cause.kind() == io::ErrorKind::NotFound => {
                    return Err(ApplyFault::Truncated);
                }
                Err(cause) => return Err(ApplyFault::Io(cause)),
            };
            // Hashed in pieces by the diff stream's own reader, so memory stays bounded.
            let read = super::pump(file, io::sink())
                .map_err(|cause| ApplyFault::Io(io::Error::other(cause.to_string())))?;
            if read.finish().digest != diff.digest {
                return Err(ApplyFault::DigestMismatch);
            }
            whole
        } else {
            let mut hasher = lgwks_std::hash::Hasher::new();
            hasher.update(diff.text.as_bytes());
            if hasher.finalize().to_hex() != diff.digest {
                return Err(ApplyFault::DigestMismatch);
            }
            let patch = self.root.join("apply.patch");
            std::fs::write(&patch, diff.text.as_bytes()).map_err(ApplyFault::Io)?;
            patch
        };
        let mut command = self.git().command(
            Some(origin),
            &guarded(&[
                OsStr::new("apply"),
                OsStr::new("--whitespace=nowarn"),
                patch.as_os_str(),
            ]),
        );
        // The folder is patched as a folder, never as part of a repository above it.
        let canonical = std::fs::canonicalize(origin).map_err(ApplyFault::Io)?;
        if let Some(parent) = canonical.parent() {
            command.env("GIT_CEILING_DIRECTORIES", parent);
        }
        let output = command.output().map_err(ApplyFault::Io)?;
        if output.status.success() {
            return Ok(());
        }
        let mut detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        clip(&mut detail, FAULT_BYTES);
        Err(ApplyFault::Git { detail })
    }
}

/// One file of a diff, as the review names it.
struct Touched {
    /// The path after the change.
    path: String,
    /// What happened to it: `new`, `deleted`, `renamed`, `link` or `changed`.
    kind: &'static str,
    /// Lines added.
    added: usize,
    /// Lines removed.
    removed: usize,
}

/// The lines the person reviews before they answer: the totals, then each file (at
/// most [`SUMMARY_FILES`]) with what happened to it and its added and removed lines.
pub(crate) fn summary(diff: &Diff) -> Vec<String> {
    let mut files: Vec<Touched> = Vec::new();
    let mut in_hunk = false;
    for line in diff.text.lines() {
        if let Some(names) = line.strip_prefix("diff --git ") {
            let path = match names.rsplit_once(" b/") {
                Some((_, after)) => after,
                None => names,
            };
            files.push(Touched {
                path: plain(path),
                kind: "changed",
                added: 0,
                removed: 0,
            });
            in_hunk = false;
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if line.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk {
            if line.starts_with('+') {
                file.added = file.added.saturating_add(1);
            } else if line.starts_with('-') {
                file.removed = file.removed.saturating_add(1);
            }
        } else if let Some(entry) = KINDS.iter().find(|entry| line.starts_with(entry.0)) {
            file.kind = entry.1;
        }
    }
    let added: usize = files.iter().map(|file| file.added).sum();
    let removed: usize = files.iter().map(|file| file.removed).sum();
    let noun = if files.len() == 1 { "file" } else { "files" };
    let mut lines = vec![format!(
        "{} {noun} changed, +{added} -{removed}",
        files.len()
    )];
    for file in files.iter().take(SUMMARY_FILES) {
        lines.push(format!(
            "{}  {}  +{} -{}",
            file.path, file.kind, file.added, file.removed
        ));
    }
    let more = files.len().saturating_sub(SUMMARY_FILES);
    if more > 0 {
        lines.push(format!("… and {more} more"));
    }
    lines
}

/// Seeded simulations of the snapshot, the apply and the summary.
#[cfg(all(test, unix))]
#[path = "sim_snapshot.rs"]
mod sim;
