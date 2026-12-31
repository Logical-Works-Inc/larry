//! Shared helpers of the isolated-session simulations (larry#243): scratch directories,
//! seeded origin folders of each shape, settings over a state directory, and a digest of a
//! whole tree that is the oracle for "the origin stayed byte-identical". The digest reads
//! the folder itself, never the code under test.

use std::io::{self, Write as _};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use lgwks_runtime::kernel::clock::Clock;
#[cfg(unix)]
use lgwks_std::json::Value;
use lgwks_std::seeded::Seeded;

use super::Settings;
#[cfg(unix)]
use super::{
    ExecError, Platform, Task, Watch,
    body::{TaskRun, finish_task, prepare_task},
    ceiling::Limits,
    gate::{Gate, Subject, admit_then, required_scopes},
    ledger::runs::Withdrawal,
    prepared::Prepared,
};
use crate::sim_error::SimError;

/// The scratch rule the integration tests hold too: one file, one owner (larry#595).
#[path = "../../tests/support/scratch_base.rs"]
mod scratch_base;
pub(crate) use scratch_base::bound_git;
use scratch_base::{guard_base, memory_base};

/// Names scratch directories apart inside one test process.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// The shape of an origin folder.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::executor) enum Shape {
    /// A git repository with one commit.
    Git,
    /// A git repository with no commit: every file is untracked.
    NoCommit,
    /// No repository at all.
    Plain,
    /// A folder inside a repository, as a person may open one.
    Subfolder,
}

#[cfg(unix)]
impl Shape {
    /// Every shape.
    pub(in crate::executor) const ALL: [Shape; 4] =
        [Shape::Git, Shape::NoCommit, Shape::Plain, Shape::Subfolder];
}

/// Scratch trees whose removal failed when their guard dropped.
static LEFT: AtomicU64 = AtomicU64::new(0);

/// A scratch directory that is empty when made and removed when dropped, so a process id the
/// system reuses never lands a test in a stale tree. The crate's tests hold it, and the checker
/// in `governance::temp_paths` allows the process id in a temp path here alone (larry#267).
#[derive(Debug)]
pub(crate) struct Scratch {
    /// The directory, resolved the way the kernel resolves it.
    path: PathBuf,
}

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // The key tree beside the scratch (larry#913) goes with it, before the tree itself.
        if let Err(cause) = scratch_base::remove_key_sidecar(&self.path) {
            LEFT.fetch_add(1, Ordering::Relaxed);
            let mut errors = io::stderr().lock();
            let said = writeln!(errors, "scratch key {} left: {cause}", self.path.display());
            if said.is_err() {
                LEFT.fetch_add(1, Ordering::Relaxed);
            }
        }
        remove_tree(&self.path);
    }
}

/// Removes a test tree when its guard drops. A tree already gone is fine; one that stays is
/// counted in [`LEFT`] and named on standard error, never dropped in silence.
fn remove_tree(path: &Path) {
    match std::fs::remove_dir_all(path) {
        Ok(()) => {}
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => {}
        Err(cause) => {
            LEFT.fetch_add(1, Ordering::Relaxed);
            let mut errors = io::stderr().lock();
            let said = writeln!(errors, "scratch {} left: {cause}", path.display());
            if said.is_err() {
                LEFT.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// A stale tree a dead process with this process id left at a fixture's old `<label>-<pid>`
/// name (larry#267): a test makes one to prove the fixture that replaced it starts empty anyway.
/// It removes itself when dropped, so a failing test leaves nothing behind either.
#[derive(Debug)]
pub(crate) struct Leftover {
    /// The old fixture's directory.
    path: PathBuf,
}

/// Whether the volume gave the entry `name` of `folder` its 8.3 name, told on standard error so that
/// a run shows whether what `test` says of such a name was put to the proof.
#[cfg(windows)]
pub(crate) fn has_short_name(folder: &Path, name: &str, test: &str) -> io::Result<bool> {
    use std::io::Write as _;

    let there = folder.join(name).symlink_metadata().is_ok();
    let said = if there {
        "was put to the proof"
    } else {
        "does not exist here, so nothing was proved of it"
    };
    let mut errors = io::stderr().lock();
    writeln!(errors, "8.3 name {name} in {test}: {said}")?;
    Ok(there)
}

/// A leftover at the old `<label>-<pid>` name, holding one stale file named `file`.
pub(crate) fn leftover(label: &str, file: &str) -> Result<Leftover, SimError> {
    let dir = std::env::temp_dir().join(format!("{label}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).or_else(|cause| {
        if cause.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(cause)
        }
    })?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(file), "left by a dead run")?;
    Ok(Leftover { path: dir })
}

impl Deref for Leftover {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl Drop for Leftover {
    fn drop(&mut self) {
        remove_tree(&self.path);
    }
}

/// The directory name of scratch number `number` under `label`: the process and the count,
/// no clock and no random.
fn scratch_name(label: &str, number: u64) -> String {
    format!("larry-243-{label}-{}-{number}", std::process::id())
}

/// A fresh empty directory under the one scratch base: one already at the name is removed first.
pub(crate) fn scratch(label: &str) -> Result<Scratch, SimError> {
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = guard_base(std::env::temp_dir())?.join(scratch_name(label, number));
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => {}
        Err(cause) => return Err(cause.into()),
    }
    scratch_base::remove_key_sidecar(&dir)?;
    scratch_base::create_scratch(&dir)?;
    Ok(Scratch {
        path: std::fs::canonicalize(dir)?,
    })
}

/// The root of a file system, in the one spelling that resolves to itself.
pub(in crate::executor) const ROOT: &str = if cfg!(windows) { r"\\?\C:\" } else { "/" };

/// `text`, whose `/tmp/` is made an absolute path of the system the test runs on: Windows takes
/// a path without a drive for a relative one.
pub(crate) fn rooted(text: &str) -> String {
    if cfg!(windows) {
        text.replace("/tmp/", "C:/tmp/")
    } else {
        text.to_owned()
    }
}

/// The journal key file a start beside the guarded state tree `state` names
/// (larry#913): beside the state directory, never inside it, made owner-only
/// once and removed when the state tree's guard drops, by the name
/// [`scratch_base::key_sidecar`] derives for the same tree.
pub(crate) fn key_file(state: &Path) -> io::Result<PathBuf> {
    let sidecar = scratch_base::key_sidecar(state)
        .ok_or_else(|| io::Error::other("a state tree with no name holds no key file beside it"))?;
    std::fs::create_dir_all(&sidecar)?;
    let file = sidecar.join("journal.key");
    if !file.try_exists()? {
        crate::private::new_file(&file)?.write_all(KEY_TEXT.as_bytes())?;
    }
    Ok(file)
}

/// The key text the support writes: the journeys' known key byte, 32 bytes as
/// hex and one newline, so a start reads it as a whole key.
const KEY_TEXT: &str = concat!(
    "4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a",
    "4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a",
    "\n",
);

/// A directory left at the next name by a dead process with the same id is gone before the
/// test starts, a scratch is empty, and dropping it removes the tree and counts no leftover.
#[test]
fn sim_tree_scratch_starts_empty_and_removes_itself() -> Result<(), SimError> {
    let stale =
        guard_base(std::env::temp_dir())?.join(scratch_name("stale", NEXT.load(Ordering::Relaxed)));
    std::fs::create_dir_all(stale.join("old"))?;
    std::fs::write(stale.join("old").join("file"), "left by a dead run")?;
    let fresh = scratch("stale")?;
    assert!(
        std::fs::read_dir(&fresh)?.next().is_none(),
        "a stale tree leaked into a fresh scratch"
    );
    std::fs::write(fresh.join("mine"), "x")?;
    let path = fresh.to_path_buf();
    drop(fresh);
    assert!(!path.exists(), "the scratch outlived its guard");
    assert_eq!(LEFT.load(Ordering::Relaxed), 0, "a removal failed");
    Ok(())
}

/// A leftover at a fixture's old name holds its stale file while it lives, a fresh scratch under
/// the same label is empty with it present, and the leftover removes itself (larry#267).
#[test]
fn sim_tree_a_leftover_at_an_old_name_never_reaches_a_fresh_scratch() -> Result<(), SimError> {
    let stale = leftover("larry-267-leftover", "hello.txt")?;
    assert!(
        stale.join("hello.txt").exists(),
        "the leftover holds the stale file the old fixture tripped on"
    );
    let fresh = scratch("larry-267-leftover")?;
    assert!(
        std::fs::read_dir(&fresh)?.next().is_none(),
        "a leftover at an old name leaked into the new fixture"
    );
    drop(fresh);
    let path = stale.to_path_buf();
    drop(stale);
    assert!(!path.exists(), "the leftover outlived its guard");
    Ok(())
}

/// A scratch is made in memory only for the temp dir nobody chose, and only on a mount that can
/// hold one: every other mount table keeps the configured directory (larry#789).
#[test]
fn a_default_temp_dir_sends_a_guard_to_memory() {
    let host = "tmpfs /dev/shm tmpfs rw,nosuid,nodev,inode64 0 0\n";
    let sized = |options: &str| format!("tmpfs /dev/shm tmpfs {options} 0 0\n");
    let docker = "shm /dev/shm tmpfs rw,nosuid,nodev,noexec,relatime,size=65536k 0 0\n";
    let shadowed = format!("{host}{}", sized("rw,size=65536k"));
    let cases = [
        ("/tmp", host.to_owned(), true),
        ("/tmp", sized("rw,size=1048576k"), true),
        ("/tmp", sized("rw,size=1048575k"), false),
        ("/tmp", docker.to_owned(), false),
        ("/tmp", sized("rw,noexec"), false),
        ("/tmp", sized("ro"), false),
        ("/tmp", sized("rw,size=lots"), false),
        ("/tmp", "/dev/sda /dev/shm ext4 rw 0 0\n".to_owned(), false),
        ("/tmp", "tmpfs /run tmpfs rw 0 0\n".to_owned(), false),
        ("/tmp", String::new(), false),
        ("/tmp", shadowed, false),
        ("/mnt/fast", host.to_owned(), false),
    ];
    for (configured, mounts, memory) in cases {
        let expected = if memory { "/dev/shm" } else { configured };
        assert_eq!(
            memory_base(PathBuf::from(configured), &mounts),
            Path::new(expected),
            "{configured} with {mounts:?}"
        );
    }
}

/// A file that grows after a reader checked its length (CWE-367): it holds a few bytes when
/// the reader looks and `end` once it has, past a read's 262,144-byte bound on even seeds.
#[derive(Debug, Clone, Copy)]
pub(in crate::executor) struct Growth {
    /// The length the reader's length check sees.
    start: usize,
    /// The length the read meets.
    pub(in crate::executor) end: usize,
    /// Whether `end` is past the bound.
    pub(in crate::executor) past: bool,
}

impl Growth {
    /// The growth `seed` draws.
    pub(in crate::executor) fn seeded(seed: u64) -> Result<Growth, SimError> {
        let mut rng = Seeded::from_seed(seed);
        let start = rng.index(1024)?;
        let past = seed.is_multiple_of(2);
        let end = if past {
            262_145_usize.saturating_add(rng.index(4096)?)
        } else {
            262_144_usize.saturating_sub(rng.index(4096)?)
        };
        Ok(Growth { start, end, past })
    }

    /// Writes `target` as the reader first sees it.
    pub(in crate::executor) fn plant(self, target: &Path) -> io::Result<()> {
        std::fs::write(target, "k".repeat(self.start))
    }

    /// Appends to `target` until it holds `end` bytes.
    pub(in crate::executor) fn grow(self, target: &Path) -> io::Result<()> {
        let mut file = std::fs::OpenOptions::new().append(true).open(target)?;
        file.write_all("k".repeat(self.end.saturating_sub(self.start)).as_bytes())
    }
}

/// The PATH the simulated executor runs under: the test process's own.
pub(in crate::executor) fn path_env() -> Result<String, SimError> {
    Ok(std::env::var("PATH")?)
}

/// Settings over `state`, with `policy` as `LARRY_POLICY` when given. The start
/// names the key file beside its own tree, never the operator's home
/// (larry#913).
pub(in crate::executor) fn settings(
    state: &Path,
    policy: Option<&str>,
) -> Result<Settings, SimError> {
    let state = state.to_string_lossy().into_owned();
    let path = path_env()?;
    let key = key_file(Path::new(&state))?.display().to_string();
    let policy = policy.map(str::to_owned);
    Ok(Settings::from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "PATH" => Some(path.clone()),
        "LARRY_POLICY" => policy.clone(),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        _ => None,
    })?)
}

/// What the person's file `index` holds under `seed`.
#[cfg(unix)]
fn content(rng: &mut Seeded, index: u64) -> Result<String, SimError> {
    let lines = rng.below(5)?.saturating_add(1);
    let mut text = String::new();
    for line in 0..lines {
        text = format!("{text}file {index} line {line} {}\n", rng.below(1000)?);
    }
    Ok(text)
}

/// One origin folder: where it is, and the files a snapshot must copy, relative and sorted.
#[cfg(unix)]
#[derive(Debug)]
pub(in crate::executor) struct Origin {
    /// The folder the person opened.
    pub(in crate::executor) dir: PathBuf,
    /// Every file a faithful copy holds.
    pub(in crate::executor) files: Vec<String>,
}

#[cfg(unix)]
impl Origin {
    /// The task whose document holds `members` over this folder, under `settings`.
    pub(in crate::executor) fn asks<'a>(
        &'a self,
        members: &str,
        settings: &'a Settings,
        prepared: &'a Prepared,
    ) -> Result<Asked<'a>, SimError> {
        let repo = self.dir.display();
        let text = format!(r#"{{"repo":"{repo}","base":"HEAD",{members}}}"#);
        let task = Task::parse(text.as_bytes()).map_err(ExecError::Task)?;
        Ok(Asked {
            id: super::identity::run_id(&task, &prepared.tenant, |_| Ok(false))?,
            limits: settings.ceilings.limits(&task, settings.timeout)?,
            origin: self,
            settings,
            prepared,
            task,
        })
    }
}

/// A task over an [`Origin`], named and bounded as a run of it is.
#[cfg(unix)]
pub(in crate::executor) struct Asked<'a> {
    /// The run's id.
    pub(in crate::executor) id: String,
    /// The task.
    task: Task,
    /// Its limits.
    limits: Limits,
    /// The folder it is over.
    origin: &'a Origin,
    /// The settings it runs under.
    settings: &'a Settings,
    /// The tenant's store and keys.
    prepared: &'a Prepared,
}

#[cfg(unix)]
impl Asked<'_> {
    /// Its run, seen by `watch`.
    pub(in crate::executor) fn run<'env>(&'env self, watch: Watch<'env>) -> TaskRun<'env> {
        TaskRun {
            task: &self.task,
            repository: &self.origin.dir,
            settings: self.settings,
            task_id: &self.id,
            limits: self.limits,
            prepared: self.prepared,
            watch,
        }
    }

    /// Runs it through the gate on `clock`, under `withdrawal`, and returns its sealed body.
    pub(in crate::executor) fn body(
        &self,
        watch: Watch<'_>,
        clock: &Clock,
        withdrawal: Option<Withdrawal<'_>>,
    ) -> Result<Value, SimError> {
        let run = self.run(watch);
        let gate = Gate {
            settings: self.settings,
            task_id: &self.id,
            task_digest: "digest",
            tenant: self.prepared.tenant,
            seal: self.prepared.seal(),
            clock: crate::runtime::live_clock().map_err(ExecError::Gate)?,
            withdrawal,
            record: None,
        };
        let subject = Subject {
            required: required_scopes(&self.task),
            path: &self.origin.dir,
            bytes: self.task.bytes(),
        };
        let report = admit_then(
            subject,
            gate,
            || prepare_task(Platform::host(), run, clock),
            |stage, commands| finish_task(run, stage, commands),
        )?;
        Ok(report.json().clone())
    }
}

/// Runs `git` with `arguments` in `dir` under a clean environment, never above `dir`.
fn git(state: &Path, dir: &Path, arguments: &[&str]) -> Result<(), SimError> {
    let mut command = Command::new("git");
    command
        .args(arguments)
        .current_dir(dir)
        .env_clear()
        .env("PATH", path_env()?)
        .env("HOME", state)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    bound_git(&mut command, dir);
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(SimError::Missing("a git step of the origin builder"))
    }
}

/// A seeded origin of `shape` under `root`. Files are `.gitignore`, top-level files and
/// files in nested folders; a `target/` folder is ignored by git shapes and copied by the
/// plain one, which has no ignore rules.
#[cfg(unix)]
pub(in crate::executor) fn origin(
    settings: &Settings,
    root: &Path,
    seed: u64,
    shape: Shape,
) -> Result<Origin, SimError> {
    super::Ledger::open(settings.state_dir())?
        .set_tenant_repo_root(settings.tenant_text(), root)?;
    let mut rng = Seeded::from_seed(seed.wrapping_add(7 << 32));
    let dir = match shape {
        Shape::Subfolder => root.join("sub"),
        Shape::Git | Shape::NoCommit | Shape::Plain => root.to_path_buf(),
    };
    std::fs::create_dir_all(dir.join("target"))?;
    let mut files = vec![String::from(".gitignore")];
    std::fs::write(dir.join(".gitignore"), "target/\n")?;
    let count = rng.below(6)?.saturating_add(2);
    for index in 0..count {
        let name = if index.checked_rem(2) == Some(0) {
            format!("f{index}.txt")
        } else {
            std::fs::create_dir_all(dir.join("nest/deep"))?;
            format!("nest/deep/g{index}.txt")
        };
        std::fs::write(dir.join(&name), content(&mut rng, index)?)?;
        files.push(name);
    }
    std::fs::write(dir.join("target/junk.o"), "build output")?;
    match shape {
        Shape::Git => settings.seed_origin(&dir)?,
        Shape::Subfolder => settings.seed_origin(root)?,
        Shape::NoCommit => git(settings.state_dir(), &dir, &["init", "--quiet"])?,
        Shape::Plain => files.push(String::from("target/junk.o")),
    }
    files.sort();
    Ok(Origin {
        dir: std::fs::canonicalize(dir)?,
        files,
    })
}

/// The crate's own test git never climbs out of its directory: inside a checkout it is refused,
/// and at the checkout's root it is served (larry#595).
#[test]
fn sim_tree_git_never_sees_the_checkout_above_its_directory() -> Result<(), SimError> {
    let checkout = scratch("ceiling")?;
    let inner = checkout.join("inner");
    std::fs::create_dir_all(&inner)?;
    git(&checkout, &checkout, &["init", "--quiet"])?;
    git(&checkout, &checkout, &["rev-parse", "--show-toplevel"])?;
    assert!(
        git(&checkout, &inner, &["rev-parse", "--show-toplevel"]).is_err(),
        "git climbed out of its directory"
    );
    Ok(())
}

/// A digest of every entry beneath `root`: its relative path, its kind and its bytes or
/// link target. `skip_git` leaves `.git` out, for comparing two folders built apart.
#[cfg(unix)]
pub(in crate::executor) fn tree_digest(root: &Path, skip_git: bool) -> Result<String, SimError> {
    let mut hasher = lgwks_std::hash::Hasher::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let mut names: Vec<_> = std::fs::read_dir(root.join(&relative))?
            .map(|entry| entry.map(|found| found.file_name()))
            .collect::<Result<_, _>>()?;
        names.sort();
        for name in names {
            if skip_git && name == ".git" {
                continue;
            }
            let path = relative.join(&name);
            let full = root.join(&path);
            let meta = std::fs::symlink_metadata(&full)?;
            hasher.update(path.to_string_lossy().as_bytes());
            if meta.is_dir() {
                hasher.update(b"\0dir\0");
                pending.push(path);
            } else if meta.is_symlink() {
                hasher.update(b"\0link\0");
                hasher.update(std::fs::read_link(&full)?.to_string_lossy().as_bytes());
            } else {
                hasher.update(b"\0file\0");
                hasher.update(&std::fs::read(&full)?);
            }
        }
    }
    Ok(hasher.finalize().to_hex())
}

/// Every file (not folder) beneath `root`, relative, sorted, with `.git` left out.
#[cfg(unix)]
pub(in crate::executor) fn files_beneath(root: &Path) -> Result<Vec<String>, SimError> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in std::fs::read_dir(root.join(&relative))? {
            let entry = entry?;
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let path = relative.join(&name);
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else {
                found.push(path.to_string_lossy().into_owned());
            }
        }
    }
    found.sort();
    Ok(found)
}
