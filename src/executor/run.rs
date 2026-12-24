//! One acceptance command in its own process group and, where the host has `setsid`, its own
//! session, under a timeout (larry#85, larry#323).

use std::cell::{Cell, RefCell};
use std::io::{self, Read};
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::ScopedJoinHandle;
use std::time::{Duration, Instant};

use lgwks_runtime::kernel::clock::Clock;

use super::ExecError;
use super::confine::{Confine, SETSID};
use super::ledger::Ledger;
use super::rlimit::{self, CommandLimits, Which};
use super::system_tool::installed;

// A command's own process group is what a timeout or a cancel kills; a target without
// one has no safe way to run it, so the build refuses rather than run it ungrouped.
#[cfg(not(unix))]
compile_error!("the executor runs each command in its own process group: Unix targets only");

/// Bytes read from a pipe per piece.
const CAPTURE_CHUNK: usize = 8_192;

/// Maximum bytes one live-output callback receives.
pub(crate) const STREAM_CHUNK: usize = 4_096;

/// A nonblocking observer for live command output. The callback runs on the bounded drain
/// readers, so it must never wait on the command or another reader.
pub(crate) type StreamCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// What one command's owner holds over it: cancellation, optional live output, the tenant's
/// limits (larry#499) and the tenant its group is recorded under (larry#781).
#[derive(Clone, Copy)]
pub(crate) struct RunHooks<'a> {
    /// Whether the owner has cancelled the command.
    cancelled: &'a dyn Fn() -> bool,
    /// The nonblocking live-output callback, when a frontend owns one.
    stream: Option<&'a StreamCallback>,
    /// What the command may use.
    limits: CommandLimits,
    /// The hex text of the tenant the command runs for.
    tenant: &'a str,
}

impl<'a> RunHooks<'a> {
    /// Builds the hooks for one command.
    pub(crate) const fn new(
        cancelled: &'a dyn Fn() -> bool,
        stream: Option<&'a StreamCallback>,
        limits: CommandLimits,
        tenant: &'a str,
    ) -> Self {
        Self {
            cancelled,
            stream,
            limits,
            tenant,
        }
    }
}

use cut::{Captured, cut_middle};
#[cfg(test)]
use cut::{HEAD_BYTES, TAIL_BYTES, cut_mark};
pub(crate) use cut::{SHOWN_HEAD_BYTES, SHOWN_TAIL_BYTES, clip};
#[cfg(test)]
pub(super) use group::GROUP_PROBE_DEADLINE;
pub(super) use group::await_gone;
use group::{await_group_gone, settle_group, status_after_kill};

/// Longest one slice of the command wait sleeps before it checks the person's cancel again
/// (larry#242): it bounds Esc-to-kill latency. `tui_journey_esc_kills_running_command` prints
/// the whole path (`esc_to_interrupted_ms`) against this 25 ms slice; the figure is MEASURED,
/// never a pass condition, because a loaded host moves it (larry#268).
const CANCEL_POLL: Duration = Duration::from_millis(25);

/// Most [`CANCEL_POLL`] slices between two asks of the store whether a running command's task was
/// withdrawn (larry#963): 500 ms, so 32 runs at once make 64 reads a second, not 1,280.
const WITHDRAWN_SLICES: u32 = 20;

/// How long a reader may keep draining once the group is settled: past it, a stream still
/// receiving bytes, or silent, belongs to a child that left the group, and the run ends typed
/// rather than joining with no deadline (larry#334). Silence is read for the grace too: a
/// sibling's fork holds the writer until its `exec` (larry#454).
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// What one acceptance command did, as the report records it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub(crate) struct CommandResult {
    /// The argv that ran.
    argv: Vec<String>,
    /// The process group the command led.
    pgid: i32,
    /// The exit code, or `None` when a signal ended the command.
    exit_code: Option<i32>,
    /// Whether the timeout fired and the group was killed.
    timed_out: bool,
    /// Whether the person cancelled the command and its group was killed
    /// (larry#242); never true together with `timed_out`.
    interrupted: bool,
    /// Standard output: its head and its tail, joined by a marker line, lossily decoded.
    stdout: String,
    /// Standard error: its head and its tail, joined by a marker line, lossily decoded.
    stderr: String,
    /// Bytes of standard output dropped between its head and its tail.
    stdout_dropped: u64,
    /// Bytes of standard error dropped between its head and its tail.
    stderr_dropped: u64,
    /// Every byte of standard output the command wrote, kept or dropped (larry#319).
    stdout_bytes: u64,
    /// Every byte of standard error the command wrote, kept or dropped (larry#319).
    stderr_bytes: u64,
    /// Whether either stream dropped bytes.
    truncated: bool,
    /// Wall-clock duration in milliseconds; measured, never used to control the run.
    duration_ms: u64,
    /// The limits the command ran under, as the report records them (larry#499).
    limits: lgwks_std::json::Value,
    /// The limits the kernel says it passed; a command with one never passed.
    exceeded: Vec<Which>,
}

impl CommandResult {
    /// The exit code, or `None` when a signal ended the command.
    pub(crate) const fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    /// Whether the timeout fired and the group was killed.
    pub(crate) const fn timed_out(&self) -> bool {
        self.timed_out
    }

    /// Whether the person cancelled the command and its group was killed (larry#242).
    pub(crate) const fn interrupted(&self) -> bool {
        self.interrupted
    }

    /// The kept standard output.
    pub(crate) fn stdout(&self) -> &str {
        self.stdout.as_str()
    }

    /// The kept standard error.
    pub(crate) fn stderr(&self) -> &str {
        self.stderr.as_str()
    }

    /// Whether any output was not kept.
    pub(crate) const fn truncated(&self) -> bool {
        self.truncated
    }

    /// The limits the kernel says the command passed, by name (larry#499).
    pub(crate) fn exceeded(&self) -> Vec<&'static str> {
        self.exceeded.iter().map(|which| which.name()).collect()
    }

    /// Whether the command passed: exit 0, in time, never cancelled and past no limit.
    pub(crate) fn passed(&self) -> bool {
        self.exit_code == Some(0)
            && !self.timed_out
            && !self.interrupted
            && self.exceeded.is_empty()
    }

    /// This result with each stream cut to its first [`SHOWN_HEAD_BYTES`] and last
    /// [`SHOWN_TAIL_BYTES`] by [`cut_middle`], each stream's dropped count set to what its mark
    /// names and `truncated` set when anything was cut: what a terminal session shows its model
    /// and keeps in its report (larry#93, larry#512).
    pub(crate) fn clipped(mut self) -> Result<CommandResult, ExecError> {
        for (text, dropped) in [
            (&mut self.stdout, &mut self.stdout_dropped),
            (&mut self.stderr, &mut self.stderr_dropped),
        ] {
            let cut = cut_middle(text, SHOWN_HEAD_BYTES, SHOWN_TAIL_BYTES, *dropped)
                .map_err(|source| spawn_failure("sh", source))?;
            if let Some(count) = cut {
                *dropped = count;
                self.truncated = true;
            }
        }
        Ok(self)
    }

    /// This result with each kept stream passed through `rewrite` (larry#589).
    pub(crate) fn rewritten(mut self, rewrite: impl Fn(&str) -> String) -> CommandResult {
        self.stdout = rewrite(&self.stdout);
        self.stderr = rewrite(&self.stderr);
        self
    }

    /// The report object for this command.
    #[must_use]
    pub(crate) fn into_json(self) -> lgwks_std::json::Value {
        lgwks_std::json::json!({
            "argv": self.argv,
            "pgid": self.pgid,
            "exit_code": self.exit_code,
            "timed_out": self.timed_out,
            "interrupted": self.interrupted,
            "stdout": self.stdout,
            "stderr": self.stderr,
            "stdout_dropped": self.stdout_dropped,
            "stderr_dropped": self.stderr_dropped,
            "stdout_bytes": self.stdout_bytes,
            "stderr_bytes": self.stderr_bytes,
            "truncated": self.truncated,
            "duration_ms": self.duration_ms,
            "limits": self.limits,
        })
    }
}

/// Where a command runs: a directory as it is, or a workspace the kernel confines it to
/// (larry#243).
#[derive(Clone, Copy)]
pub(crate) enum Place<'a> {
    /// This directory, open to whatever the command does in it.
    Open(&'a Path),
    /// This confinement's tree, behind its wrapper, with `TMPDIR` at its scratch directory.
    Confined(&'a Confine),
    /// An MCP server the person added: this directory, its standard input kept (larry#685).
    Server(&'a Path),
}

/// Runs `argv` in `place` in a process group of its own, and a session of its own where the host
/// has `setsid`, with the environment cleared to PATH, HOME (the workspace), and LANG=C, under
/// the rlimits of `hooks` and, where the host delegates one, in a cgroup of its own (larry#499).
/// The leader's exit, a timeout, or the person's cancel (`cancelled`, polled at most
/// [`CANCEL_POLL`] apart, larry#242) kills the whole group; a timeout and an interrupt are reported as `timed_out` and `interrupted`,
/// never both at once. The group waits read one deadline from the live clock this
/// builds (`crate::runtime::live_clock`, larry#268), so no wait is decided by a count of
/// yields.
pub(crate) fn run_command(
    argv: &[String],
    place: Place<'_>,
    path_env: &str,
    timeout: Duration,
    ledger: &Ledger,
    task_id: &str,
    hooks: RunHooks<'_>,
) -> Result<CommandResult, ExecError> {
    let started_at = Instant::now();
    // The one timeline the group waits read, built the way the gate builds its own (the
    // runtime's `live_clock`, larry#268), so a host whose clock reads before the epoch
    // refuses with nothing run.
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    let (mut command, program) = command_for(argv, place, path_env, hooks.limits)?;
    let program = program.as_str();
    // Each stream is a socket pair, not a pipe: the parent's end has a read timeout, so the
    // drain can end on the command's status instead of blocking on a writer that left the
    // group (larry#334).
    let (stdout_pipe, stdout_child) = capture_pair(program)?;
    let (stderr_pipe, stderr_child) = capture_pair(program)?;
    command
        .stdout(Stdio::from(OwnedFd::from(stdout_child)))
        .stderr(Stdio::from(OwnedFd::from(stderr_child)));
    // Computed before the spawn: an overflow found inside the scope below would leave
    // the live leader unkilled, and the scope would wait on it.
    let deadline = clock.now().checked_add(timeout).ok_or_else(|| {
        spawn_failure(program, io::Error::other("the command deadline overflowed"))
    })?;
    let spawned = command.spawn();
    // The parent's copies of the child's stream ends would keep every stream open for the
    // whole run, so the drain could never see their end (larry#334).
    drop(command);
    let mut child = spawned.map_err(|source| spawn_failure(program, source))?;
    let pgid = match i32::try_from(child.id()) {
        Ok(pid) => pid,
        Err(error) => {
            let refusal = spawn_failure(program, io::Error::other(error));
            return Err(discard(&mut child, refusal));
        }
    };
    // The command waits behind its gate until its group is in the ledger (larry#645).
    // A command's input is empty, so the gate's pipe closes here: `_` binds nothing.
    let owner = (ledger, hooks.tenant, task_id, hooks.limits);
    let (identity, _, admitted) = track(&clock, &mut child, pgid, program, owner)?;

    let unread = RefCell::new(None);
    let cancelled = stops(&hooks, ledger, task_id, &unread);
    let (status_sender, status_receiver) = mpsc::sync_channel::<io::Result<ExitStatus>>(1);
    let settled = Arc::new(AtomicBool::new(false));
    let waited = std::thread::scope(
        |scope| -> Result<(io::Result<ExitStatus>, bool, bool, Drained, Drained), ExecError> {
            // Both readers share the command's own clock, so the drain grace is decided on the
            // timeline the timeout and the group waits read (larry#516).
            let reader = |pipe: UnixStream| {
                let (settled, stream) = (Arc::clone(&settled), hooks.stream.cloned());
                let clock = &clock;
                scope.spawn(move || capture_on_clock(pipe, clock, &settled, stream.as_ref()))
            };
            let stdout_reader = reader(stdout_pipe);
            let stderr_reader = reader(stderr_pipe);
            // The receiver outlives the wait unless the wait already failed, and that
            // failure is what the scope returns, so a send with no receiver has no reader.
            scope.spawn(move || status_sender.send(child.wait()));
            let (status, timed_out, interrupted) =
                match wait_for_status(&clock, &status_receiver, pgid, deadline, &cancelled) {
                    Ok(waited) => waited,
                    Err(cause) => {
                        // The readers stop at the grace past this flag, so the scope ends with
                        // the failure instead of waiting on a stream nobody closed.
                        settled.store(true, Ordering::Relaxed);
                        return Err(cause);
                    }
                };
            // The leader is gone; a background member still in the group must die too, and the
            // group is confirmed gone before the readers are told to stop: a stream still open
            // past that belongs to a child that left the group (larry#334).
            if let Err(cause) =
                settle_group(&clock, pgid).and_then(|()| await_group_gone(&clock, pgid))
            {
                settled.store(true, Ordering::Relaxed);
                return Err(cause);
            }
            settled.store(true, Ordering::Relaxed);
            let stdout = join_reader(stdout_reader, program)?;
            let stderr = join_reader(stderr_reader, program)?;
            Ok((status, timed_out, interrupted, stdout, stderr))
        },
    );
    // The slice is read and removed on every path, the failed wait's included (larry#499).
    let mut slice = admitted.close(&clock, hooks.limits);
    let (status, timed_out, interrupted, stdout, stderr) = waited?;
    let status = status.map_err(|source| spawn_failure(program, source))?;
    slice.exceeded.extend(rlimit::signalled(status));
    ledger.remove(&identity)?;
    if let Some(fault) = unread.take() {
        return Err(fault);
    }
    if stdout.open || stderr.open {
        // A child that left the group and kept a stream open is reported, and the run ends:
        // the report would otherwise claim whole streams it could not read (larry#334).
        return Err(output_held(program));
    }
    let (stdout_bytes, stderr_bytes) = (stdout.captured.bytes, stderr.captured.bytes);
    let (stdout_text, stdout_dropped) = stdout.captured.into_text();
    let (stderr_text, stderr_dropped) = stderr.captured.into_text();
    let elapsed = started_at.elapsed();
    let duration_ms = elapsed
        .as_secs()
        .saturating_mul(1_000)
        .saturating_add(u64::from(elapsed.subsec_millis()));
    Ok(CommandResult {
        argv: argv.to_vec(),
        pgid,
        exit_code: status.code(),
        timed_out,
        interrupted,
        stdout: stdout_text,
        stderr: stderr_text,
        stdout_dropped,
        stderr_dropped,
        stdout_bytes,
        stderr_bytes,
        truncated: stdout_dropped > 0 || stderr_dropped > 0,
        duration_ms,
        limits: rlimit::record(hooks.limits, &slice.report, &slice.exceeded),
        exceeded: slice.exceeded,
    })
}

/// What a running command polls: the owner's cancel, or a withdrawal of the run from outside
/// it (larry#772). The owner is asked every slice. The store is asked at the first slice, then
/// at gaps that double up to [`WITHDRAWN_SLICES`] (larry#963): a short command hears a withdrawal
/// as fast as before, a long one within 500 ms. A store that cannot answer ends the command too,
/// and leaves its fault in `unread`.
fn stops<'run>(
    hooks: &'run RunHooks<'_>,
    ledger: &'run Ledger,
    task_id: &'run str,
    unread: &'run RefCell<Option<ExecError>>,
) -> impl Fn() -> bool + 'run {
    let asks = Backoff::default();
    move || {
        (hooks.cancelled)()
            || asks.due()
                && match ledger.run_withdrawn(hooks.tenant, task_id) {
                    Ok(withdrawn) => withdrawn,
                    Err(fault) => {
                        unread.replace(Some(fault));
                        true
                    }
                }
    }
}

/// Which slices of a wait ask the store: the first, then at gaps of 1, 2, 4 and so on slices, at
/// most [`WITHDRAWN_SLICES`].
#[derive(Default)]
pub(super) struct Backoff {
    /// Slices to pass before the next ask.
    left: Cell<u32>,
    /// The gap the last ask set.
    gap: Cell<u32>,
}

impl Backoff {
    /// Whether this slice asks.
    pub(super) fn due(&self) -> bool {
        if let Some(left) = self.left.get().checked_sub(1) {
            self.left.set(left);
            if left > 0 {
                return false;
            }
        }
        let gap = self.gap.get().saturating_mul(2).clamp(1, WITHDRAWN_SLICES);
        self.gap.set(gap);
        self.left.set(gap);
        true
    }
}

/// The command that runs `argv` in `place`, held behind `hold`'s start gate, and the program it
/// starts, in a process group of its own (a session too where the host has `setsid`) with the
/// environment cleared to PATH, HOME
/// (the workspace) and LANG=C, under the rlimits of `limits`. A confined command is the platform's wrapper plus the model's argv,
/// so the kernel confines it and everything it forks; the result still names the model's argv.
///
/// A wrapper reports a program it cannot start as an exit code of its own, which reads as the
/// command's judgement (larry#598), so a program the host lacks is refused here, before any
/// wrapper; `program::startable` says which names are looked up.
pub(super) fn command_for(
    argv: &[String],
    place: Place<'_>,
    path_env: &str,
    limits: CommandLimits,
) -> Result<(Command, String), ExecError> {
    let empty = || spawn_failure("", io::Error::other("acceptance command is empty"));
    let Some(named) = argv.first() else {
        return Err(empty());
    };
    let (workspace, scratch, confine) = match place {
        Place::Open(path) | Place::Server(path) => (path, None, None),
        Place::Confined(confine) => (confine.tree(), Some(confine.scratch()), Some(confine)),
    };
    program::startable(named, scratch, workspace, path_env)
        .map_err(|source| spawn_failure(named, source))?;
    // util-linux `setsid` gives the command a session of its own, with no controlling terminal.
    // A confined command takes it from its wrapper, which on Linux always starts with it
    // (larry#386); macOS has none and its profile refuses `/dev/tty` (larry#323). Exactly one:
    // a second would find a session leader, fork, and leave the executor waiting on its parent.
    // Each wrapper word runs by the path [`installed`] finds, never a name the command's `PATH`
    // could answer from the model's tree (larry#1032).
    let setsid = installed(SETSID);
    let launch: Vec<String> = match (confine, setsid.as_ref()) {
        (Some(confine), _) => confine.launch(argv).map_err(ExecError::Confine)?,
        (None, Some(setsid)) => [std::slice::from_ref(setsid), argv].concat(),
        (None, None) => argv.to_vec(),
    };
    let session = launch
        .first()
        .is_some_and(|word| Some(word) == setsid.as_ref());
    let Some(program) = launch.first() else {
        return Err(empty());
    };
    // The child is the gate and then, in the same process, the program: its pid, start and
    // group are the command's.
    let mut command = hold::held(&launch, matches!(place, Place::Server(_)), limits)
        .map_err(|source| spawn_failure(program, source))?;
    command
        .current_dir(workspace)
        .env_clear()
        .env("PATH", path_env)
        .env("HOME", workspace)
        .env("LANG", "C");
    if let Some(directory) = scratch {
        command.env("TMPDIR", directory);
    }
    if !session {
        #[cfg(unix)]
        command.process_group(0);
    }
    Ok((command, program.clone()))
}

/// Waits for the command's status in slices of at most [`CANCEL_POLL`] until
/// `deadline`, a reading of `clock` (larry#436): the timeout is decided on the injected
/// timeline, never the wall, so a seeded run on a virtual clock drives it. It checks `cancelled`
/// after each slice: the person's Esc ends a running command, not only the next step
/// (larry#242). A cancel kills the group and takes the status exactly as the deadline does, so
/// exactly one of `interrupted` and `timed_out` is set; a waiter that ends without a status is
/// the fault it always was.
fn wait_for_status(
    clock: &Clock,
    receiver: &mpsc::Receiver<io::Result<ExitStatus>>,
    pgid: i32,
    deadline: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<(io::Result<ExitStatus>, bool, bool), ExecError> {
    loop {
        let left = deadline.saturating_sub(clock.now());
        if left.is_zero() {
            settle_group(clock, pgid)?;
            let status = killed_status(clock, receiver, pgid)?;
            return Ok((status, true, false));
        }
        match receiver.recv_timeout(CANCEL_POLL.min(left)) {
            Ok(status) => return Ok((status, false, false)),
            Err(RecvTimeoutError::Timeout) => {
                if cancelled() {
                    settle_group(clock, pgid)?;
                    let status = killed_status(clock, receiver, pgid)?;
                    return Ok((status, false, true));
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Ok((
                    Err(io::Error::other("the waiter ended without a status")),
                    false,
                    false,
                ));
            }
        }
    }
}

/// Keeps the first `HEAD_BYTES` and the last `TAIL_BYTES` of a stream, and counts the bytes
/// between them, reading to the end in pieces so memory is bounded. The shipped drain is
/// [`capture_on_clock`]; this arm is the seeded sim's reference and takes any `Read`.
#[cfg(test)]
fn capture(mut pipe: impl Read) -> io::Result<Captured> {
    let mut captured = Captured::default();
    let mut chunk = [0_u8; CAPTURE_CHUNK];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                let filled = chunk.get(..read).ok_or_else(|| {
                    io::Error::other("a read reported more bytes than its buffer holds")
                })?;
                captured.push(filled)?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    if captured.tail.len() > TAIL_BYTES {
        captured.trim()?;
    }
    Ok(captured)
}

/// What a bounded drain read: the captured stream and whether a child still held it open when
/// the drain stopped.
struct Drained {
    /// The head, the tail and the counts of the stream read so far.
    captured: Captured,
    /// Whether the write end was still open when the drain stopped, so the stream is not whole.
    open: bool,
}

/// One output stream as a socket pair: the child writes to the second end and the executor
/// reads the first with a read timeout, so no reader blocks past the command's status
/// (larry#334). A pipe cannot carry a read timeout through the standard library, and a
/// detached reader thread would leak while an escaped child holds the write end.
///
/// The timeout is armed here, before the command runs. Darwin refuses `SO_RCVTIMEO` with
/// `EINVAL` on a socket pair whose writing end the child has already closed, so arming it in
/// the reader thread raced every command that finished first.
fn capture_pair(argv0: &str) -> Result<(UnixStream, UnixStream), ExecError> {
    let (reader, writer) = UnixStream::pair().map_err(|source| spawn_failure(argv0, source))?;
    reader
        .set_read_timeout(Some(CANCEL_POLL))
        .map_err(|source| spawn_failure(argv0, source))?;
    Ok((reader, writer))
}

/// Reads one stream until its end, or until the command's group is settled and its writer is
/// still there. Past `settled`, a stream that keeps yielding bytes or stays silent is given
/// [`DRAIN_GRACE`] from the first settled read and then reported open, read on `clock`, the
/// command's own, never the wall (larry#516),
/// so a child that left the group cannot hold the run (larry#334). The read timeout
/// [`capture_pair`] armed makes the flag visible within [`CANCEL_POLL`], so a cancel is
/// honoured just as quickly.
fn capture_on_clock(
    mut stream: impl Read,
    clock: &Clock,
    settled: &AtomicBool,
    callback: Option<&StreamCallback>,
) -> io::Result<Drained> {
    let read = |chunk: &mut [u8]| stream.read(chunk);
    drain_with_callback(read, || clock.now(), settled, callback)
}

/// [`capture_on_clock`]'s decisions over a read and a reading the caller supplies, so a seeded
/// sim can script each reading of the grace (larry#334, SD-4).
#[cfg(test)]
fn drain(
    read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    now: impl Fn() -> Duration,
    settled: &AtomicBool,
) -> io::Result<Drained> {
    drain_with_callback(read, now, settled, None)
}

/// The bounded drain with an optional live-output callback. The ordinary drain remains the
/// seeded reference path; the callback path keeps the report capture and its head+tail bounds
/// unchanged while splitting every observed read into at most [`STREAM_CHUNK`] bytes.
fn drain_with_callback(
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    now: impl Fn() -> Duration,
    settled: &AtomicBool,
    callback: Option<&StreamCallback>,
) -> io::Result<Drained> {
    let mut captured = Captured::default();
    let mut chunk = [0_u8; CAPTURE_CHUNK];
    let mut grace: Option<Duration> = None;
    loop {
        // Read the flag before the read: a read issued once the group is known gone, which
        // still finds nothing, was issued against a peer that is really still there. A read
        // issued before the flag was seen may merely have raced the group's last exit.
        let settled_now = settled.load(Ordering::Relaxed);
        if settled_now {
            let at = now();
            // The sum saturates, so a clock already at the end of its range reads as past the
            // grace: the stream is reported open, never awaited without a bound.
            if at >= *grace.get_or_insert_with(|| at.saturating_add(DRAIN_GRACE)) {
                return Ok(Drained {
                    captured,
                    open: true,
                });
            }
        }
        match read(&mut chunk) {
            Ok(0) => {
                // The tail is cut to its bounded size here, as the reference capture does:
                // the marker line and the reported counts depend on it.
                captured.trim()?;
                return Ok(Drained {
                    captured,
                    open: false,
                });
            }
            Ok(read) => {
                let filled = chunk.get(..read).ok_or_else(|| {
                    io::Error::other("a read reported more bytes than its buffer holds")
                })?;
                if let Some(callback) = callback {
                    for piece in filled.chunks(STREAM_CHUNK) {
                        callback(piece);
                    }
                }
                captured.push(filled)?;
            }
            // A silent read is retried like an interrupted one, settled or not: a sibling command
            // forked between this pair's creation and its own `exec` holds a copy of the writer,
            // and on a loaded host that copy outlives many read timeouts (larry#454). The grace
            // above, on the clock, is what ends a stream a child that left the group still holds.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(error),
        }
    }
}

/// The typed refusal of a command whose stream a child outside its group still holds open.
fn output_held(argv0: &str) -> ExecError {
    spawn_failure(
        argv0,
        io::Error::other("an output stream stayed open after the command ended"),
    )
}

/// Waits for one bounded reader and turns its failure into a typed error.
fn join_reader(
    reader: ScopedJoinHandle<'_, io::Result<Drained>>,
    argv0: &str,
) -> Result<Drained, ExecError> {
    match reader.join() {
        Ok(Ok(drained)) => Ok(drained),
        Ok(Err(source)) => Err(spawn_failure(argv0, source)),
        Err(payload) => {
            let text = format!(
                "output reader panicked: {}",
                crate::panic_text(payload.as_ref())
            );
            Err(spawn_failure(argv0, io::Error::other(text)))
        }
    }
}

/// The status of a leader whose group was just signalled, the signal repeated each
/// [`CANCEL_POLL`] slice until it arrives (larry#442).
fn killed_status(
    clock: &Clock,
    receiver: &mpsc::Receiver<io::Result<ExitStatus>>,
    pgid: i32,
) -> Result<io::Result<ExitStatus>, ExecError> {
    status_after_kill(clock, receiver, pgid, CANCEL_POLL, || {
        settle_group(clock, pgid)
    })
}

/// Builds a spawn failure that names the program.
fn spawn_failure(argv0: &str, source: io::Error) -> ExecError {
    ExecError::Spawn {
        argv0: argv0.to_owned(),
        source,
    }
}

/// Kills the leader and the group of a child that could not be tracked, then returns the
/// error, or the reap failure that names it when the group or the leader could not be ended.
///
/// The leader is killed itself, and first: until `setsid` has made its group, `killpg` finds
/// nothing and reads as gone, so the wait below would last as long as the command (larry#442,
/// larry#590). A dead leader forks no more, and its unreaped pid keeps the group id its own.
/// A leader that refused the kill is never waited on, for the same reason.
fn abandon(clock: &Clock, child: &mut Child, pgid: i32, error: ExecError) -> ExecError {
    let killed = child.kill();
    let settled = settle_group(clock, pgid);
    if let Err(fault) = killed {
        return ExecError::cleanup(
            error,
            "the leader could not be killed",
            ExecError::Reap(fault),
        );
    }
    let waited = child.wait();
    if let Err(fault) = settled {
        return ExecError::cleanup(error, "the group could not be settled", fault);
    }
    if let Err(fault) = waited {
        return ExecError::cleanup(
            error,
            "the leader could not be reaped",
            ExecError::Reap(fault),
        );
    }
    error
}

/// Kills and reaps a child whose group id is unknown, then returns the error, or the reap
/// failure that names it when the child could not be ended.
fn discard(child: &mut Child, error: ExecError) -> ExecError {
    if let Err(fault) = child.kill() {
        return ExecError::cleanup(
            error,
            "the child could not be killed",
            ExecError::Reap(fault),
        );
    }
    if let Err(fault) = child.wait() {
        return ExecError::cleanup(
            error,
            "the child could not be reaped",
            ExecError::Reap(fault),
        );
    }
    error
}

/// What of a command's output is kept and shown (larry#206, larry#512).
#[path = "cut.rs"]
mod cut;

/// Settling a command's process group, bounded by one clock reading (larry#268, larry#427).
#[path = "group.rs"]
mod group;

/// Holding a command until its group is recorded (larry#645).
#[path = "hold.rs"]
mod hold;
use hold::track;

/// One MCP server's process, from its start to its dead group (larry#685).
#[path = "server_process.rs"]
mod server_process;
pub(super) use server_process::with_server;

/// Running one of the executor's own children until it exits or is stopped (larry#963).
#[path = "until.rs"]
mod until;
#[cfg(test)]
pub(super) use until::UNBOUNDED;
pub(super) use until::{Stop, status_until};

/// Looking a command's program up before it is wrapped (larry#598).
#[path = "program.rs"]
mod program;

/// Seeded simulations of the bounded capture (larry#206).
#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;

/// Seeded simulations of the bounded drain's grace, on a virtual clock (larry#334).
#[cfg(test)]
#[path = "sim_drain.rs"]
mod sim_drain;
