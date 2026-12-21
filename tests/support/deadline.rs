//! One failure deadline for the journeys' waits (larry#268).
//!
//! A wait ends when the event it needs arrives: a pipe a command opens, a row the executor
//! inserts, a file a command writes. A count of yields is not that bound, because on a
//! loaded host it ends early and on an idle host it ends late; a wait that never gets its
//! event fails inside [`PATIENCE`], naming what it waited for. A read refused by the wait's own
//! transient condition, such as a database lock, is retried inside the same bound so the last
//! cause is reported when it passes (larry#294). Included by path into
//! `tests/support/exec_cli.rs`, `tests/support/pty.rs` and `tests/governance_journey.rs`, and
//! every helper here is exercised by the tests at the end of this file.

use std::error::Error;
use std::fs::File;
use std::io;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The bound a wait may take before the host is called broken: a failure deadline, never
/// the pace of a working one. The gates run every journey binary at once, so a child's
/// clone and its first command can wait seconds for a core.
pub(crate) const PATIENCE: Duration = Duration::from_secs(30);

/// A FIFO release armed over the journey's workspaces (larry#252, larry#552). The streamed
/// command's first line is proved before its FIFO is released, so the release sits on
/// the happy path; every other exit (a failed wait, a refused assertion) drops this
/// guard, which opens, ignoring failure, any `stream.fifo` still present so the `cat` holding
/// the command sees its writer, then EOF, and never orphans the command past the test.
/// An explicit release opens write-only, which blocks until the command holds the FIFO
/// open for reading: a read-write open never blocks, so releasing before `cat` opened
/// it was lost and `second` never printed (missing "second" under load, larry#552).
pub(crate) struct FifoRelease {
    /// Every live workspace tree is joined under here.
    workspaces: PathBuf,
    /// Whether [`FifoRelease::release`] already ran; a spent guard drops silently.
    done: bool,
}

impl FifoRelease {
    /// Arms the guard over `workspaces`; nothing is opened yet.
    pub(crate) fn arm(workspaces: PathBuf) -> Self {
        Self {
            workspaces,
            done: false,
        }
    }

    /// Releases `fifo` now and disarms the guard; the drop after success is a no-op.
    /// The open is write-only, so it blocks until the command holds the FIFO for
    /// reading, inside [`PATIENCE`]: the reader's open is the event, never a sleep
    /// (larry#552). Closing at once then hands that reader EOF so it finishes.
    pub(crate) fn release(&mut self, fifo: &Path) -> io::Result<()> {
        let writer =
            await_fifo_writer(fifo).map_err(|cause| io::Error::other(format!("{cause}")))?;
        drop(writer);
        self.done = true;
        Ok(())
    }
}

impl Drop for FifoRelease {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        for fifo in find_fifos(&self.workspaces) {
            if let Err(cause) = release_fifo(&fifo) {
                STUCK.fetch_add(1, Ordering::Relaxed);
                let mut errors = io::stderr().lock();
                let said = writeln!(
                    errors,
                    "{{\"fifo\":\"release-refused\",\"entry\":\"{}\",\"refused\":\"{cause}\"}}",
                    fifo.display()
                );
                if said.is_err() {
                    STUCK.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Pipes the drop release could not end, counted so a stuck pipe is never silent.
static STUCK: AtomicU64 = AtomicU64::new(0);

/// One test binary's own FIFO guard root, claimed by an atomic directory creation and removed
/// when the guard drops. Concurrent test binaries each claim a different path.
struct GuardRoot {
    /// The directory this guard owns.
    path: PathBuf,
}

impl GuardRoot {
    /// Claims the first free `larry-fifo-guard-<attempt>` under the temp dir.
    fn new() -> io::Result<Self> {
        let base = std::env::temp_dir();
        for attempt in 0..4096_u32 {
            let path = base.join(format!("larry-fifo-guard-{attempt}"));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(cause) if cause.kind() == io::ErrorKind::AlreadyExists => {}
                Err(cause) => return Err(cause),
            }
        }
        Err(io::Error::other("no free fifo guard root"))
    }

    /// The directory this guard owns.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for GuardRoot {
    fn drop(&mut self) {
        let removed = match std::fs::remove_dir_all(&self.path) {
            Ok(()) => Ok(()),
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(cause) => Err(cause),
        };
        assert!(
            std::thread::panicking() || removed.is_ok(),
            "the fifo guard root {} outlived its guard: {removed:?}",
            self.path.display()
        );
    }
}

/// Every `stream.fifo` still present under `workspaces`, one per live workspace tree.
fn find_fifos(workspaces: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(workspaces)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("tree").join("stream.fifo"))
        .filter(|path| path.exists())
        .collect()
}

/// Opens `fifo` read-write and closes it at once: the blocked reader's open completes,
/// then EOF ends it, so the command holding it can finish.
fn release_fifo(fifo: &Path) -> io::Result<()> {
    let handle = File::options().read(true).write(true).open(fifo)?;
    drop(handle);
    Ok(())
}

/// A pid no live process holds: the largest positive `i32` less one, so the group it names
/// is already gone.
const DEAD_PID: i32 = 2_147_483_646;

/// Waits until `probe` answers `Some`, yielding between checks, and returns its answer. A
/// probe that answers `None` for `within` fails with `what` and the bound it passed.
pub(crate) fn await_until<T>(
    what: &str,
    within: Duration,
    mut probe: impl FnMut() -> Result<Option<T>, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    let started = Instant::now();
    loop {
        if let Some(value) = probe()? {
            return Ok(value);
        }
        if started.elapsed() >= within {
            return Err(format!("{what} did not happen within {within:?}").into());
        }
        std::thread::yield_now();
    }
}

/// [`await_until`] within [`PATIENCE`].
pub(crate) fn await_event<T>(
    what: &str,
    probe: impl FnMut() -> Result<Option<T>, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    await_until(what, PATIENCE, probe)
}

/// Waits until `probe` answers `Some`, retrying a refusal inside `within` and returning its
/// answer. A read of a database another writer holds the lock on answers `SQLITE_BUSY` for a
/// moment, so that refusal is the wait's own condition and not a failed journey (larry#294). A
/// probe that never answers fails at the deadline, naming the event, the bound and the last
/// refusal, so a permanent fault is reported rather than retried away.
pub(crate) fn await_retrying<T>(
    what: &str,
    within: Duration,
    mut probe: impl FnMut() -> Result<Option<T>, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    let started = Instant::now();
    let mut last: Option<Box<dyn Error>> = None;
    loop {
        match probe() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => {}
            Err(cause) => last = Some(cause),
        }
        if started.elapsed() >= within {
            return Err(match last {
                Some(cause) => format!("{what} did not happen within {within:?}: {cause}").into(),
                None => format!("{what} did not happen within {within:?}").into(),
            });
        }
        std::thread::yield_now();
    }
}

/// Waits until process group `pgid` is gone, within [`PATIENCE`]. Killed members may linger
/// briefly as zombies, so the group's own exit is the event and the deadline only bounds a
/// failure.
pub(crate) fn await_group_exit(pgid: i32) -> Result<(), Box<dyn Error>> {
    await_event(&format!("process group {pgid} is gone"), || {
        match lgwks_std::process::process_group_exists(pgid)? {
            true => Ok(None),
            false => Ok(Some(())),
        }
    })
}

/// Opens `fifo` for writing on a thread of its own and returns the handle within [`PATIENCE`].
///
/// The open blocks until a reader opens the pipe, so the pipe is the event itself: a command
/// that runs `cat < fifo` has started, and the handle this returns keeps it blocked until the
/// caller drops it. A command that never reaches the read fails the wait inside the bound
/// instead of hanging the journey; on that failure a reader is opened to release the thread,
/// and every failure says how the writer thread ended.
pub(crate) fn await_fifo_writer(fifo: &Path) -> Result<File, Box<dyn Error>> {
    let path = fifo.to_path_buf();
    let (sender, opened) = sync_channel(1);
    // The thread hands back an open the waiter no longer took, so no send result is lost.
    let writer = std::thread::Builder::new()
        .name(String::from("fifo-writer"))
        .spawn(move || {
            let handle = File::options().write(true).open(&path);
            sender.send(handle).err().map(|unsent| unsent.0)
        })?;
    match opened.recv_timeout(PATIENCE) {
        Ok(Ok(handle)) => match writer.join() {
            Ok(None) => Ok(handle),
            Ok(Some(late)) => Err(format!("the fifo writer kept an open it sent: {late:?}").into()),
            Err(panic) => Err(format!("the fifo writer thread panicked: {panic:?}").into()),
        },
        Ok(Err(cause)) => Err(format!(
            "{} could not be opened for writing: {cause}; {}",
            fifo.display(),
            joined(writer)
        )
        .into()),
        Err(RecvTimeoutError::Timeout) => {
            // A reader unblocks the waiting open, so the thread ends instead of staying parked
            // on a pipe nobody will use; whether that reader opened is part of the failure.
            let released = match File::open(fifo) {
                Ok(release) => format!("a reader released the waiting open: {release:?}"),
                Err(cause) => format!("the waiting open could not be released: {cause}"),
            };
            Err(format!(
                "no command opened {} for reading within {:?}; {released}; {}",
                fifo.display(),
                PATIENCE,
                joined(writer)
            )
            .into())
        }
        Err(RecvTimeoutError::Disconnected) => Err(format!(
            "{} never answered its open; {}",
            fifo.display(),
            joined(writer)
        )
        .into()),
    }
}

/// How the fifo writer thread ended, for a failure message: it delivered its open, kept an open
/// the waiter no longer took, or panicked.
fn joined(writer: JoinHandle<Option<io::Result<File>>>) -> String {
    match writer.join() {
        Ok(None) => String::from("the writer thread delivered its open"),
        Ok(Some(late)) => format!("the writer thread's open came after the wait ended: {late:?}"),
        Err(panic) => format!("the fifo writer thread panicked: {panic:?}"),
    }
}

/// Every wait this module offers, against the events and refusals each meets: an answer that
/// is there at once comes back, an answer that never comes fails naming its bound, a pipe that
/// cannot be opened fails typed, and a group no process holds is already gone.
#[test]
fn every_wait_answers_on_its_event_or_fails_by_name() -> Result<(), Box<dyn Error>> {
    let immediate = await_event("the immediate answer", || Ok(Some(7_u32)))?;
    assert_eq!(immediate, 7, "a probe that answers at once is returned");

    let bound = Duration::from_millis(50);
    let message = match await_until::<u32>("the answer that never comes", bound, || Ok(None)) {
        Ok(value) => return Err(format!("a wait with no event answered {value}").into()),
        Err(cause) => cause.to_string(),
    };
    assert!(
        message.contains("the answer that never comes") && message.contains("did not happen"),
        "the failure names the event and its bound: {message}"
    );

    let missing = std::env::temp_dir()
        .join("larry-no-such-directory-for-a-fifo")
        .join("hold");
    let refusal = match await_fifo_writer(&missing) {
        Ok(_) => return Err("a pipe under a directory that does not exist opened".into()),
        Err(cause) => cause.to_string(),
    };
    assert!(
        refusal.contains("larry-no-such-directory-for-a-fifo"),
        "the refusal names the pipe: {refusal}"
    );

    await_group_exit(DEAD_PID)?;
    Ok(())
}

/// A read refused every time fails the wait at its deadline naming the last refusal: a refusal
/// the wait's own writer causes is retried, and a permanent one is reported, never swallowed
/// (larry#294).
#[test]
fn a_wait_whose_reads_keep_failing_names_the_last_cause() -> Result<(), Box<dyn Error>> {
    let bound = Duration::from_millis(50);
    let message = match await_retrying::<u32>("the ledger row", bound, || {
        Err("database is locked".into())
    }) {
        Ok(value) => return Err(format!("a wait whose reads all failed answered {value}").into()),
        Err(cause) => cause.to_string(),
    };
    assert!(
        message.contains("did not happen within") && message.contains("database is locked"),
        "the failure names the wait, its bound and the last refusal: {message}"
    );
    Ok(())
}

/// A FIFO guard releases a still present pipe when it drops and disarms after an
/// explicit release, and a missing pipe is a typed refusal: a failed journey never leaves
/// the `cat` holding its command (larry#252).
#[test]
fn a_fifo_guard_releases_on_drop_and_disarms_after_release() -> Result<(), Box<dyn Error>> {
    let root = GuardRoot::new()?;
    let tree = root.path().join("probe").join("tree");
    std::fs::create_dir_all(&tree)?;
    let fifo = tree.join("stream.fifo");
    std::fs::write(&fifo, b"")?;
    {
        let _guard = FifoRelease::arm(root.path().join("probe"));
    }
    assert!(
        fifo.exists(),
        "a drop release ends the pipe's reader, never removes the pipe"
    );
    assert_eq!(
        STUCK.load(Ordering::Acquire),
        0,
        "a present pipe releases, nothing sticks"
    );
    {
        let mut guard = FifoRelease::arm(root.path().join("probe"));
        guard.release(&fifo)?;
        assert!(
            guard.release(&tree.join("absent")).is_err(),
            "a missing pipe is refused, not released"
        );
    }
    Ok(())
}

/// Concurrent guards take separate roots and neither removes the other's files.
#[test]
fn two_fifo_guards_made_and_dropped_at_once_keep_separate_roots() -> Result<(), Box<dyn Error>> {
    for _ in 0..16 {
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(GuardRoot::new);
            let second = scope.spawn(GuardRoot::new);
            (first.join(), second.join())
        });
        let first = first.map_err(|cause| {
            io::Error::other(format!("the first guard thread panicked: {cause:?}"))
        })??;
        let second = second.map_err(|cause| {
            io::Error::other(format!("the second guard thread panicked: {cause:?}"))
        })??;
        assert_ne!(
            first.path(),
            second.path(),
            "concurrent guards claim separate roots"
        );
        std::fs::write(first.path().join("first"), b"one")?;
        std::fs::write(second.path().join("second"), b"two")?;
        drop(first);
        assert!(
            second.path().join("second").exists(),
            "dropping one guard leaves the other's files"
        );
        drop(second);
    }
    Ok(())
}
