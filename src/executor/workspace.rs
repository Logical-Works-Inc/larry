//! Clone-per-task workspaces, their staged diff, and the sweep of stale ones (larry#85).
//!
//! A run lives in `<state>/ws/<task_id>/`: the work tree `tree/`, where the task's
//! commands run, and the clone's git directory `git/` beside it. The executor's own
//! git calls name both explicitly, so a command that deletes `tree/.git` or points it
//! at another repository (the origin's, say) never redirects them.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use super::ExecError;
use super::command::{Owner, Stop};
use super::private_tree;
use super::run::status_until;
use crate::faults::{Fault, Faults};

#[cfg(unix)]
mod mode;
mod snapshot;
#[cfg(test)]
#[cfg(unix)]
pub(crate) use snapshot::ApplyFault;
pub(crate) use snapshot::summary;

/// Largest diff kept for one task, in bytes; a longer diff is cut and sealed as truncated (larry#206).
pub(crate) const DIFF_LIMIT: usize = 1_048_576;

/// The file in the workspace root that holds every byte of the last diff, the whole change a
/// yes applies however long it is (ADR 0251). The root is outside the work tree and the state
/// directory no confined command reads.
pub(crate) const CHANGE_FILE: &str = "change.patch";

/// Bytes read from git's diff stream per piece.
const STREAM_CHUNK: usize = 8_192;

/// Bytes of git's stderr kept for an error message; the rest is drained.
const STDERR_LIMIT: u64 = 65_536;

/// Git under the executor's environment: PATH only, HOME at the state directory, no system config.
struct Git<'a> {
    /// The state directory, which is also HOME for git.
    state: &'a Path,
    /// The PATH git runs under.
    path_env: &'a str,
}

impl Git<'_> {
    /// The git command under the executor's environment, inside `directory` when given.
    fn command(&self, directory: Option<&Path>, arguments: &[&OsStr]) -> Command {
        let mut command = Command::new("git");
        command
            .args(arguments)
            .env_clear()
            .env("PATH", self.path_env)
            .env("HOME", self.state)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null());
        if let Some(path) = directory {
            command.current_dir(path);
        }
        command
    }

    /// Runs git with `arguments`, inside `directory` when given, and returns its output.
    fn output(&self, directory: Option<&Path>, arguments: &[&OsStr]) -> Result<Output, ExecError> {
        self.command(directory, arguments)
            .output()
            .map_err(spawn_error)
    }
}

/// The typed failure of a git process that could not be started.
fn spawn_error(source: io::Error) -> ExecError {
    ExecError::Spawn {
        argv0: "git".to_owned(),
        source,
    }
}

/// Returns a git call's stdout, or a typed failure that names the step and carries git's stderr.
fn require(output: Output, step: &'static str) -> Result<Vec<u8>, ExecError> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(ExecError::Git {
            step,
            detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// `--<name>=<path>` as one git argument.
fn flag(name: &str, path: &Path) -> OsString {
    let mut argument = OsString::from(format!("--{name}="));
    argument.push(path.as_os_str());
    argument
}

/// One task's clone; removed when dropped, whether the run succeeded or not.
#[non_exhaustive]
pub(crate) struct Workspace {
    /// The run's directory, `<state>/ws/<task_id>`, holding `tree/` and `git/`.
    root: PathBuf,
    /// The work tree the task's commands run in.
    tree: PathBuf,
    /// The clone's git directory, outside the work tree.
    git_dir: PathBuf,
    /// The state directory, which is HOME for git in this workspace.
    state: PathBuf,
    /// The PATH git runs under in this workspace.
    path_env: String,
    /// Where its secondary faults go; its host sets its own channel (larry#515).
    pub(super) faults: Faults,
    /// The entries a copy of a folder left out, since their names can open `.git` (larry#1071).
    withheld: Vec<PathBuf>,
}

impl Workspace {
    /// Clones `repo` locally and checks out `base` detached, in a new workspace named `task_id`.
    /// Never a `git worktree`: a worktree shares the origin's `.git`. `stop` is asked while
    /// git runs, and its refusal ends git with its whole group and is the answer (larry#963).
    pub(crate) fn create(
        state: &Path,
        repo: &Path,
        base: &str,
        task_id: &str,
        path_env: &str,
        stop: Stop<'_>,
    ) -> Result<Workspace, ExecError> {
        let root = private_tree(state, &["ws", task_id]).map_err(ExecError::Workspace)?;
        // Built before any git call: a failed clone or checkout still leaves a directory to remove.
        let workspace = Workspace {
            tree: root.join("tree"),
            git_dir: root.join("git"),
            root,
            state: state.to_path_buf(),
            path_env: path_env.to_owned(),
            faults: Faults::operator(Some(state)),
            withheld: Vec::new(),
        };
        // A nested clone, the "before" one, is its run's: the run holds the lock, not the name.
        let run = task_id.split_once('/').map_or(task_id, |(run, _)| run);
        workspace.populate(
            repo,
            base,
            Owner {
                state,
                task_id: run,
            },
            stop,
        )?;
        Ok(workspace)
    }

    /// Clones `repo` into the work tree and checks out `base` detached, until `stop` refuses.
    /// Git's group is on record under `owner` while it runs.
    fn populate(
        &self,
        repo: &Path,
        base: &str,
        owner: Owner<'_>,
        stop: Stop<'_>,
    ) -> Result<(), ExecError> {
        let ended = |command: Command| status_until(&command, "git", owner, stop);
        let separate = flag("separate-git-dir", &self.git_dir);
        let clone = ended(self.git().command(
            None,
            &[
                OsStr::new("clone"),
                OsStr::new("--local"),
                OsStr::new("--no-hardlinks"),
                OsStr::new("--quiet"),
                separate.as_os_str(),
                OsStr::new("--"),
                repo.as_os_str(),
                self.tree.as_os_str(),
            ],
        ))?;
        if !clone.success() {
            return Err(ExecError::NotARepo {
                repo: repo.to_path_buf(),
            });
        }
        let checkout = ended(self.bound_command(&[
            OsStr::new("checkout"),
            OsStr::new("--detach"),
            OsStr::new("--quiet"),
            OsStr::new(base),
        ]))?;
        if !checkout.success() {
            return Err(ExecError::BadBase {
                base: base.to_owned(),
            });
        }
        Ok(())
    }

    /// Sets the channel of this workspace's secondary faults to its host's, and tells it once of
    /// the entries the copy left out (larry#1071).
    pub(super) fn report_to(&mut self, faults: &Faults) {
        self.faults = faults.clone();
        if let Some(first) = self.withheld.first() {
            self.faults.emit(Fault::Withheld {
                entry: first.clone(),
                entries: self.withheld.len(),
            });
        }
    }

    /// The work tree the task's commands run in.
    #[must_use]
    pub(crate) fn path(&self) -> &Path {
        self.tree.as_path()
    }

    /// Stages everything in the work tree and returns the staged diff against `base`, streamed
    /// through the BLAKE3 hasher with its head kept (larry#206). `None` when the commands destroyed
    /// the work tree itself.
    pub(crate) fn diff(&self, base: &str) -> Result<Option<Diff>, ExecError> {
        if !self.tree.is_dir() {
            return Ok(None);
        }
        require(self.bound(&[OsStr::new("add"), OsStr::new("-A")])?, "add")?;
        self.stream_diff(base).map(Some)
    }

    /// Streams git's staged diff against `base` into a sink. The diff is never buffered whole,
    /// and git's stderr is kept to `STDERR_LIMIT` bytes and drained past it. `--binary` carries
    /// each binary file whole: without it a binary file is one "Binary files differ" line that
    /// `git apply` refuses, and the atomic apply drops every other file of the change with it
    /// (larry#904).
    fn stream_diff(&self, base: &str) -> Result<Diff, ExecError> {
        let mut command = self.bound_command(&[
            OsStr::new("diff"),
            OsStr::new("--cached"),
            OsStr::new("--binary"),
            OsStr::new("--no-color"),
            OsStr::new("--no-ext-diff"),
            OsStr::new(base),
        ]);
        let spill = File::create(self.root.join(CHANGE_FILE)).map_err(ExecError::Workspace)?;
        let (stdout, stdout_end) = io::pipe().map_err(ExecError::Workspace)?;
        let (stderr, stderr_end) = io::pipe().map_err(ExecError::Workspace)?;
        command.stdout(stdout_end).stderr(stderr_end);
        let child = command.spawn().map_err(spawn_error)?;
        // The command holds the pipes' write ends: while it lives, neither stream ends.
        drop(command);
        supervise(child, stdout, stderr, io::BufWriter::new(spill))
    }

    /// Runs git against this workspace's own git directory and work tree, named explicitly,
    /// so nothing the commands left in the work tree can redirect it.
    fn bound(&self, arguments: &[&OsStr]) -> Result<Output, ExecError> {
        self.bound_command(arguments).output().map_err(spawn_error)
    }

    /// The git command bound to this workspace's git directory and work tree.
    fn bound_command(&self, arguments: &[&OsStr]) -> Command {
        let git_dir = flag("git-dir", &self.git_dir);
        let work_tree = flag("work-tree", &self.tree);
        let mut full: Vec<&OsStr> = vec![git_dir.as_os_str(), work_tree.as_os_str()];
        full.extend_from_slice(arguments);
        self.git().command(Some(&self.root), &full)
    }

    /// Git bound to this workspace's environment.
    fn git(&self) -> Git<'_> {
        Git {
            state: self.state.as_path(),
            path_env: self.path_env.as_str(),
        }
    }
}

/// A workspace that cannot be removed when it drops is a directory under `<state>/ws` that no
/// live run owns, so the next start's sweep collects it; its channel counts and reports it
/// (larry#343, larry#515).
impl Drop for Workspace {
    fn drop(&mut self) {
        let removed = remove_workspace(&self.root, &self.faults);
        if let Some(refused) = stranded_cause(&removed) {
            self.faults.stranded(&self.root, refused);
        }
    }
}

/// Why a removal left a workspace behind, or `None` when nothing was: a tree already gone is
/// not stranded, and every other refusal is, so the next start's sweep collects it
/// (larry#334, larry#343).
fn stranded_cause(removed: &Result<(), ExecError>) -> Option<String> {
    match *removed {
        Ok(()) => None,
        Err(ExecError::Workspace(ref error)) if error.kind() == io::ErrorKind::NotFound => None,
        Err(ref cause) => Some(cause.to_string()),
    }
}

/// Whether a removal left a workspace behind (larry#334).
#[cfg(all(test, unix))]
fn strands(removed: &Result<(), ExecError>) -> bool {
    stranded_cause(removed).is_some()
}

/// Resets `root` and every directory beneath it to owner rwx before the tree is removed
/// (larry#334, larry#366).
#[cfg(unix)]
fn reset_modes(root: &Path, faults: &Faults) -> io::Result<()> {
    mode::reset(root, faults)
}

/// Off Unix no workspace is ever made (larry#962), so a tree found there is not Larry's to remove.
#[cfg(not(unix))]
fn reset_modes(_root: &Path, _faults: &Faults) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Removes a workspace after resetting every directory beneath it to owner rwx. A command
/// may have left a directory with no permission, and removing a tree has to list each
/// directory, so the tree was otherwise undeletable and the next start refused every run
/// (larry#334).
fn remove_workspace(root: &Path, faults: &Faults) -> Result<(), ExecError> {
    reset_modes(root, faults).map_err(ExecError::Workspace)?;
    std::fs::remove_dir_all(root).map_err(ExecError::Workspace)
}

/// One sweep entry that could not be settled: the directory is kept and this is why. A
/// per-entry refusal is reported as a typed event and never refuses the run (larry#334).
#[derive(Debug)]
pub(crate) struct SweepFault {
    /// The entry the sweep left in place.
    entry: PathBuf,
    /// Why it could not be settled.
    cause: ExecError,
}

impl SweepFault {
    /// Reports the fault as one typed event on its host's channel.
    pub(crate) fn report(&self, faults: &Faults) {
        faults.emit(Fault::SweepKept {
            entry: self.entry.clone(),
            refused: self.cause.to_string(),
        });
    }
}

/// The diff a report records (larry#206): its first `DIFF_LIMIT` bytes, whether anything was cut
/// past them, and the full diff's byte count and BLAKE3 digest.
pub(crate) struct Diff {
    /// The kept bytes, lossily decoded.
    pub(crate) text: String,
    /// Whether the full diff is longer than the kept bytes.
    pub(crate) truncated: bool,
    /// The full diff's length in bytes.
    pub(crate) bytes: u64,
    /// The BLAKE3 digest of the full diff, as 64 hex characters.
    pub(crate) digest: String,
}

/// A diff streamed through the BLAKE3 hasher: it keeps the head and counts every byte, so
/// memory holds at most `DIFF_LIMIT` bytes however large the change is (larry#206).
pub(crate) struct DiffSink {
    /// The first `DIFF_LIMIT` bytes.
    head: Vec<u8>,
    /// Whether any byte came past the head.
    truncated: bool,
    /// Every byte pushed so far.
    bytes: u64,
    /// The hash of every byte pushed so far.
    hasher: lgwks_std::hash::Hasher,
}

impl DiffSink {
    /// An empty sink.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            head: Vec::new(),
            truncated: false,
            bytes: 0,
            hasher: lgwks_std::hash::Hasher::new(),
        }
    }

    /// Adds the next piece of the diff, in the order git wrote it.
    pub(crate) fn push(&mut self, piece: &[u8]) -> io::Result<()> {
        let length = u64::try_from(piece.len()).map_err(io::Error::other)?;
        self.bytes = self
            .bytes
            .checked_add(length)
            .ok_or_else(|| io::Error::other("the diff is longer than u64 bytes"))?;
        self.hasher.update(piece);
        let room = DIFF_LIMIT.saturating_sub(self.head.len());
        self.head.extend(piece.iter().take(room));
        self.truncated = self.truncated || room < piece.len();
        Ok(())
    }

    /// The diff as the report records it.
    #[must_use]
    pub(crate) fn finish(self) -> Diff {
        Diff {
            text: String::from_utf8_lossy(&self.head).into_owned(),
            truncated: self.truncated,
            bytes: self.bytes,
            digest: self.hasher.finalize().to_hex(),
        }
    }
}

/// The four report members a staged diff contributes. `None`, when the commands destroyed the
/// work tree, records no diff, which acceptance already refuses (larry#206).
#[must_use]
pub(crate) fn report_members(diff: Option<Diff>) -> [(&'static str, lgwks_std::json::Value); 4] {
    match diff {
        Some(diff) => [
            ("diff", lgwks_std::json::json!(diff.text)),
            ("diff_truncated", lgwks_std::json::json!(diff.truncated)),
            ("diff_bytes", lgwks_std::json::json!(diff.bytes)),
            ("diff_digest", lgwks_std::json::json!(diff.digest)),
        ],
        None => [
            ("diff", lgwks_std::json::Value::Null),
            ("diff_truncated", lgwks_std::json::json!(false)),
            ("diff_bytes", lgwks_std::json::Value::Null),
            ("diff_digest", lgwks_std::json::Value::Null),
        ],
    }
}

/// Feeds every piece of git's diff stream to a sink, and whole to `spill`, until the stream ends.
fn pump(mut stdout: impl Read, mut spill: impl Write) -> Result<DiffSink, ExecError> {
    let mut sink = DiffSink::new();
    let mut chunk = [0_u8; STREAM_CHUNK];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => {
                spill.flush().map_err(ExecError::Workspace)?;
                return Ok(sink);
            }
            Ok(read) => {
                let filled = chunk.get(..read).ok_or_else(|| {
                    ExecError::Workspace(io::Error::other(
                        "a read reported more bytes than its buffer holds",
                    ))
                })?;
                sink.push(filled).map_err(ExecError::Workspace)?;
                spill.write_all(filled).map_err(ExecError::Workspace)?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(ExecError::Workspace(error)),
        }
    }
}

/// Reads a started diff to its end and waits for it on every path, so no child is left behind
/// whatever failed (larry#620, CWE-404). A diff stream that failed ends git at once; one that
/// ended whole is never signalled.
fn supervise(
    mut child: Child,
    stdout: impl Read,
    stderr: impl Read + Send,
    spill: impl Write,
) -> Result<Diff, ExecError> {
    let (sunk, errors, ended) = std::thread::scope(|scope| {
        let errors = scope.spawn(move || read_capped(stderr));
        let sunk = pump(stdout, spill);
        let ended = if sunk.is_err() { child.kill() } else { Ok(()) };
        (sunk, errors.join(), ended)
    });
    let status = child.wait().map_err(spawn_error);
    let sink = match (sunk, ended) {
        (Ok(sink), _) => sink,
        (Err(cause), Ok(())) => return Err(cause),
        (Err(cause), Err(kill)) => {
            return Err(diff_failed(&format!(
                "{cause}; the diff child could not be killed: {kill}"
            )));
        }
    };
    let kept = match errors {
        Ok(kept) => kept.map_err(ExecError::Workspace)?,
        Err(payload) => {
            let text = format!(
                "the diff stderr reader panicked: {}",
                crate::panic_text(payload.as_ref())
            );
            return Err(ExecError::Workspace(io::Error::other(text)));
        }
    };
    if status?.success() {
        Ok(sink.finish())
    } else {
        Err(diff_failed(String::from_utf8_lossy(&kept).trim()))
    }
}

/// Keeps the first `STDERR_LIMIT` bytes of a pipe and drains the rest, so git never blocks on it.
fn read_capped(pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut kept = Vec::new();
    let mut limited = pipe.take(STDERR_LIMIT);
    limited.read_to_end(&mut kept)?;
    let mut rest = limited.into_inner();
    io::copy(&mut rest, &mut io::sink())?;
    Ok(kept)
}

/// A failed `git diff`, named by its step and carrying git's stderr.
fn diff_failed(detail: &str) -> ExecError {
    ExecError::Git {
        step: "diff",
        detail: detail.to_owned(),
    }
}

/// Makes `dir`, whose files are already written, a repository with one commit of them: the
/// test fixtures' origin repository. Background maintenance is off before the commit, so only
/// the fixture ever changes it (larry#138). Test-only since the eval entry point left (larry#903).
#[cfg(all(test, unix))]
pub(crate) fn seed_origin(state: &Path, path_env: &str, dir: &Path) -> Result<(), ExecError> {
    let git = Git { state, path_env };
    let steps: [(&'static str, &[&str]); 8] = [
        ("init", &["init", "--quiet"]),
        ("config", &["config", "maintenance.auto", "false"]),
        ("config", &["config", "gc.auto", "0"]),
        ("config", &["config", "user.name", "larry"]),
        ("config", &["config", "user.email", "fixture@larry.invalid"]),
        ("config", &["config", "commit.gpgsign", "false"]),
        ("add", &["add", "-A"]),
        ("commit", &["commit", "--quiet", "--message", "origin"]),
    ];
    for (step, arguments) in steps {
        let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
        require(git.output(Some(dir), &arguments)?, step)?;
    }
    Ok(())
}

/// Removes every `<state>/ws/*` directory that no live ledger row names and whose
/// run is not live: a concurrent run's workspace is kept between its clone and its
/// first command.
///
/// `live` is the caller's liveness proof, because a run id carries no process id
/// any more (larry#182 defect 3): the executor asks its journals' locks.
///
/// Returns the entries kept because they could not be settled: a per-entry refusal
/// is reported and skipped, never a refusal of the run (larry#334).
pub(crate) fn sweep(
    faults: &Faults,
    state: &Path,
    live: &[String],
    owner_live: impl Fn(&str) -> Result<bool, ExecError>,
) -> Result<Vec<SweepFault>, ExecError> {
    sweep_dir(&state.join("ws"), live, owner_live, |root| {
        remove_workspace(root, faults)
    })
}

/// The entries of `root`, or `None` when it does not exist: a state directory that has
/// never run anything holds nothing to sweep.
fn listing(root: &Path) -> Result<Option<std::fs::ReadDir>, ExecError> {
    match std::fs::read_dir(root) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ExecError::Workspace(error)),
    }
}

/// Removes every directory under `root` that `live` does not name and whose owner is gone.
/// Only directories are candidates; a file under `root` is nobody's. An entry whose liveness
/// probe errors is kept (its owner may be live and unprovable), and an entry that cannot be
/// removed is kept: either way it is one typed fault, never a refusal of the run (larry#334).
fn sweep_dir(
    root: &Path,
    live: &[String],
    owner_live: impl Fn(&str) -> Result<bool, ExecError>,
    remove: impl Fn(&Path) -> Result<(), ExecError>,
) -> Result<Vec<SweepFault>, ExecError> {
    let Some(entries) = listing(root)? else {
        return Ok(Vec::new());
    };
    let mut faults = Vec::new();
    for entry in entries {
        let entry = entry.map_err(ExecError::Workspace)?;
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            continue;
        };
        match entry.file_type().map_err(ExecError::Workspace) {
            Ok(kind) if kind.is_dir() => {}
            Ok(_) => continue,
            Err(cause) => {
                faults.push(SweepFault {
                    entry: entry.path(),
                    cause,
                });
                continue;
            }
        }
        if live.iter().any(|id| id.as_str() == text) {
            continue;
        }
        let owned = match owner_live(text) {
            Ok(owned) => owned,
            Err(cause) => {
                faults.push(SweepFault {
                    entry: entry.path(),
                    cause,
                });
                continue;
            }
        };
        if owned {
            continue;
        }
        if let Err(cause) = remove(&entry.path()) {
            faults.push(SweepFault {
                entry: entry.path(),
                cause,
            });
        }
    }
    Ok(faults)
}

/// Seeded adversarial simulations of the sweep (larry#182 defect 3).
#[cfg(all(test, unix))]
#[path = "sim_workspace.rs"]
mod sim;
