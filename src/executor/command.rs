//! What a command is asked for and what it answers, on every platform. Running one is `run`'s on
//! Unix; `run_windows` starts nothing and refuses (larry#962, ADR 0270).

use std::cell::Cell;
use std::io;
use std::path::Path;
use std::sync::Arc;

use super::ExecError;
use super::confine::Confine;
use super::rlimit::Which;

/// What of a command's output is kept and shown (larry#206, larry#512).
#[path = "cut.rs"]
pub(in crate::executor) mod cut;
pub(crate) use cut::{SHOWN_HEAD_BYTES, SHOWN_TAIL_BYTES, clip};

/// A nonblocking observer for live command output. The callback runs on the bounded drain
/// readers, so it must never wait on the command or another reader.
pub(crate) type StreamCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Most cancel slices between two asks of the store whether a running command's task was
/// withdrawn (larry#963): 500 ms, so 32 runs at once make 64 reads a second, not 1,280.
pub(super) const WITHDRAWN_SLICES: u32 = 20;

/// What one acceptance command did, as the report records it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub(crate) struct CommandResult {
    /// The argv that ran.
    pub(super) argv: Vec<String>,
    /// The process group the command led.
    pub(super) pgid: i32,
    /// The exit code, or `None` when a signal ended the command.
    pub(super) exit_code: Option<i32>,
    /// Whether the timeout fired and the group was killed.
    pub(super) timed_out: bool,
    /// Whether the person cancelled the command and its group was killed
    /// (larry#242); never true together with `timed_out`.
    pub(super) interrupted: bool,
    /// Standard output: its head and its tail, joined by a marker line, lossily decoded.
    pub(super) stdout: String,
    /// Standard error: its head and its tail, joined by a marker line, lossily decoded.
    pub(super) stderr: String,
    /// Bytes of standard output dropped between its head and its tail.
    pub(super) stdout_dropped: u64,
    /// Bytes of standard error dropped between its head and its tail.
    pub(super) stderr_dropped: u64,
    /// Every byte of standard output the command wrote, kept or dropped (larry#319).
    pub(super) stdout_bytes: u64,
    /// Every byte of standard error the command wrote, kept or dropped (larry#319).
    pub(super) stderr_bytes: u64,
    /// Whether either stream dropped bytes.
    pub(super) truncated: bool,
    /// Wall-clock duration in milliseconds; measured, never used to control the run.
    pub(super) duration_ms: u64,
    /// The limits the command ran under, as the report records them (larry#499).
    pub(super) limits: lgwks_std::json::Value,
    /// The limits the kernel says it passed; a command with one never passed.
    pub(super) exceeded: Vec<Which>,
    /// Nothing runs on Windows, so no result exists there (larry#962).
    #[cfg(windows)]
    _never: std::convert::Infallible,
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
    /// [`SHOWN_TAIL_BYTES`] by [`cut::cut_middle`], each stream's dropped count set to what its mark
    /// names and `truncated` set when anything was cut: what a terminal session shows its model
    /// and keeps in its report (larry#93, larry#512).
    pub(crate) fn clipped(mut self) -> Result<CommandResult, ExecError> {
        for (text, dropped) in [
            (&mut self.stdout, &mut self.stdout_dropped),
            (&mut self.stderr, &mut self.stderr_dropped),
        ] {
            let cut = cut::cut_middle(text, SHOWN_HEAD_BYTES, SHOWN_TAIL_BYTES, *dropped)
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

/// The run a clone is made for.
#[derive(Clone, Copy)]
pub(super) struct Owner<'a> {
    /// The state directory.
    pub(super) state: &'a Path,
    /// The run's id, whose lock says whether the clone may be ended.
    pub(super) task_id: &'a str,
}

/// Asked whether a child may go on; its first refusal ends the child.
pub(super) type Stop<'a> = &'a dyn Fn() -> Result<(), ExecError>;

/// Builds a spawn failure that names the program.
pub(super) fn spawn_failure(argv0: &str, source: io::Error) -> ExecError {
    ExecError::Spawn {
        argv0: argv0.to_owned(),
        source,
    }
}
