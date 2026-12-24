//! Secondary faults (larry#515, ADR 0169): what goes wrong beside the outcome a caller already
//! gets back, or where there is no caller to hand it to, as in a drop or a sweep.
//!
//! Each is one typed event naming its state directory, sent on that directory's channel, a
//! [`Faults`] value the host owns and passes down. A channel no host claimed, or one whose host
//! cannot take an event, writes one JSON line on standard error, the operator's channel. A line
//! that cannot be written is counted, and the count goes out on the next one.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lgwks_macros::Error;
use lgwks_std::json::{Value, json};

/// One secondary fault.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum Fault {
    /// A run's liveness lock could not be removed.
    #[error("a run's lock could not be removed: {refused}")]
    LockKept {
        /// The refusal.
        refused: String,
    },
    /// A failed run's journal could not be removed.
    #[error("the journal {entry:?} could not be removed: {refused}")]
    JournalKept {
        /// The journal left behind.
        entry: PathBuf,
        /// The refusal.
        refused: String,
    },
    /// A failed run's record could not be made durable.
    #[error("the failed run's record could not be made durable: {refused}")]
    RecordUnsealed {
        /// The refusal.
        refused: String,
    },
    /// A session's commands removed its work tree, so there is no change to offer.
    #[error("the commands removed the session's work tree")]
    TreeGone,
    /// A workspace could not be removed when its run ended.
    #[error("the workspace {entry:?} could not be removed: {refused}")]
    Stranded {
        /// The tree left behind.
        entry: PathBuf,
        /// The refusal.
        refused: String,
        /// How many this channel's state directory has stranded.
        stranded: u64,
    },
    /// A start-up sweep kept an entry it could not settle.
    #[error("the sweep kept {entry:?}: {refused}")]
    SweepKept {
        /// The entry kept.
        entry: PathBuf,
        /// The refusal.
        refused: String,
    },
    /// A recovery kept a journal for the next start.
    #[error("the recovery kept {entry:?}: {refused}")]
    RecoveryKept {
        /// The journal kept.
        entry: PathBuf,
        /// The refusal.
        refused: String,
    },
    /// A mode reset met a link and left it as it was.
    #[error("the link {entry:?} was left as it is")]
    #[cfg(unix)]
    LinkKept {
        /// The link.
        entry: PathBuf,
    },
    /// The copy of a folder left out entries whose names can open `.git` on some file system
    /// (larry#1071).
    #[error(
        "left out of the copy, since the name can open .git on some file systems: {entry:?} ({entries} in all)"
    )]
    Withheld {
        /// The first entry left out.
        entry: PathBuf,
        /// How many were.
        entries: usize,
    },
    /// An MCP reply could not be encoded, so the fallback reply went instead.
    #[error("a reply could not be encoded: {refused}")]
    ReplyUnencodable {
        /// The refusal.
        refused: String,
    },
    /// A session's checkpoint before a step was not written; the session went on, and the
    /// checkpoint before it is the one a resume finds (larry#886).
    #[error("a session checkpoint was not written: {refused}")]
    CheckpointUnwritten {
        /// The refusal.
        refused: String,
    },
    /// A store refused to roll back the transaction a dropped ledger left open, so its connection
    /// was taken off the shelf and the lease was served by another (larry#1053).
    #[error("the store {store:?} refused a rollback, so its connection was dropped: {refused}")]
    RollbackRefused {
        /// The store.
        store: PathBuf,
        /// The refusal.
        refused: String,
    },
}

impl Fault {
    /// The fault as a JSON object, before its state directory is added.
    fn json(&self) -> Value {
        match *self {
            Self::LockKept { ref refused } => json!({ "run": "lock_kept", "refused": refused }),
            Self::JournalKept {
                ref entry,
                ref refused,
            } => json!({ "run": "journal_kept", "entry": shown(entry), "refused": refused }),
            Self::RecordUnsealed { ref refused } => {
                json!({ "run": "record_unsealed", "refused": refused })
            }
            Self::TreeGone => json!({ "session": "tree_gone" }),
            Self::Stranded {
                ref entry,
                ref refused,
                stranded,
            } => json!({
                "sweep": "stranded",
                "entry": shown(entry),
                "refused": refused,
                "stranded": stranded,
            }),
            Self::SweepKept {
                ref entry,
                ref refused,
            } => json!({ "sweep": "kept", "entry": shown(entry), "refused": refused }),
            Self::RecoveryKept {
                ref entry,
                ref refused,
            } => json!({ "recovery": "kept", "entry": shown(entry), "refused": refused }),
            #[cfg(unix)]
            Self::LinkKept { ref entry } => {
                json!({ "workspace": "link", "entry": shown(entry) })
            }
            Self::Withheld { ref entry, entries } => {
                json!({ "workspace": "withheld", "entry": shown(entry), "entries": entries })
            }
            Self::ReplyUnencodable { ref refused } => {
                json!({ "mcp": "reply_unencodable", "refused": refused })
            }
            Self::CheckpointUnwritten { ref refused } => {
                json!({ "session": "checkpoint_unwritten", "refused": refused })
            }
            Self::RollbackRefused {
                ref store,
                ref refused,
            } => json!({
                "ledger": "rollback_refused",
                "entry": shown(store),
                "refused": refused,
            }),
        }
    }
}

/// A path as an event names it.
fn shown(path: &Path) -> String {
    format!("{}", path.display())
}

/// One fault and the state directory it happened under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Event {
    /// The state directory; `None` when the process has none, as an MCP server with no executor.
    pub(crate) state: Option<PathBuf>,
    /// What went wrong.
    pub(crate) fault: Fault,
}

impl Event {
    /// The event as the operator's channel carries it.
    pub(crate) fn json(&self) -> Value {
        let mut line = self.fault.json();
        if let Some(object) = line.as_object_mut() {
            let state = self.state.as_deref().map(shown);
            object.insert(String::from("state"), json!(state));
        }
        line
    }
}

/// A host's channel: whether it took the event.
type Sink = Arc<dyn Fn(&Event) -> bool + Send + Sync>;

/// The channel of one state directory's secondary faults. A clone is the same channel: it
/// shares the counts, so every part of one host reports into one place.
#[derive(Clone)]
pub(crate) struct Faults {
    /// The directory every event names.
    state: Option<PathBuf>,
    /// The host that claimed the events; `None` writes them to standard error.
    sink: Option<Sink>,
    /// Workspaces under this directory that could not be removed.
    stranded: Arc<AtomicU64>,
    /// Operator lines that could not be written and are not yet reported.
    lost: Arc<AtomicU64>,
}

impl fmt::Debug for Faults {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Faults")
            .field("state", &self.state)
            .field("hosted", &self.sink.is_some())
            .finish_non_exhaustive()
    }
}

impl Faults {
    /// The channel of `state` onto standard error, until a host claims it.
    pub(crate) fn operator(state: Option<&Path>) -> Faults {
        Faults {
            state: state.map(Path::to_path_buf),
            sink: None,
            stranded: Arc::new(AtomicU64::new(0)),
            lost: Arc::new(AtomicU64::new(0)),
        }
    }

    /// This channel claimed by `sink`, with the same counts. A `sink` that answers `false`
    /// sends its event to standard error.
    pub(crate) fn hosted_by(
        &self,
        sink: impl Fn(&Event) -> bool + Send + Sync + 'static,
    ) -> Faults {
        Faults {
            sink: Some(Arc::new(sink)),
            ..self.clone()
        }
    }

    /// Sends `fault` as one event. The caller keeps its own outcome: nothing here fails.
    pub(crate) fn emit(&self, fault: Fault) {
        self.emit_to(&mut io::stderr(), fault);
    }

    /// [`Self::emit`] with `operator` as the operator's channel. A line it refuses is counted
    /// as any lost line is, and the refusal is also answered, for a caller that has a second
    /// place to say it (larry#527, ADR 0178). `None` when the host or the channel took it.
    pub(crate) fn emit_to(&self, operator: &mut impl Write, fault: Fault) -> Option<io::Error> {
        let event = Event {
            state: self.state.clone(),
            fault,
        };
        if self.sink.as_ref().is_some_and(|sink| sink(&event)) {
            return None;
        }
        write_line(operator, &event, &self.lost)
    }

    /// Counts one more workspace under this directory that could not be removed, and reports it.
    pub(crate) fn stranded(&self, entry: &Path, refused: String) {
        let stranded = self
            .stranded
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        self.emit(Fault::Stranded {
            entry: entry.to_path_buf(),
            refused,
            stranded,
        });
    }
}

/// Writes `event` as one line of `out`, carrying the number of lines `lost` before it. A write
/// that fails is added to `lost` and answered.
fn write_line(out: &mut impl Write, event: &Event, lost: &AtomicU64) -> Option<io::Error> {
    let before = lost.swap(0, Ordering::AcqRel);
    let mut line = event.json();
    if before > 0
        && let Some(object) = line.as_object_mut()
    {
        object.insert(String::from("lost"), json!(before));
    }
    let unwritten = writeln!(out, "{line}").err()?;
    lost.fetch_add(before.saturating_add(1), Ordering::AcqRel);
    Some(unwritten)
}

#[cfg(test)]
#[path = "faults_tests.rs"]
pub(crate) mod tests;
