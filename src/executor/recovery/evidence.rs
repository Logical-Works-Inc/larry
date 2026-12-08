//! The evidence a recovery keeps of each dead run, before it reaches the store (larry#502,
//! ADR 0257): one sweep's journals read, written in one transaction, and removed only once
//! that transaction returns. The store's rows, its quota and its reads are
//! `executor::ledger::evidence`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::contracts::authority::Scope;
use crate::executor::ExecError;
use crate::executor::ledger::Ledger;
use crate::executor::ledger::evidence::{Evidence, KeptRun};
use crate::faults::{Fault, Faults};
use crate::governance::read::{ReadFault, read_bounded};

use super::{JOURNALS_DIR, Recovery, RunLock, task_of};

/// The most journal bytes one store write carries: a sweep holds at most this much evidence
/// in memory, and the store's write is one transaction, so a start of a full window costs one
/// sync rather than one per journal.
pub(super) const EVIDENCE_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// One dead run's journal read, its evidence not yet in the store.
pub(super) struct Draft {
    /// The run's id, as its journal was named.
    pub(super) task_id: String,
    /// The tenant the journal named, `''` when it named none.
    pub(super) tenant: String,
    /// What the recovery made of the journal.
    pub(super) evidence: Evidence,
    /// The journal's bytes, kept whole so the evidence can be replayed.
    pub(super) journal: Vec<u8>,
    /// The file the evidence is of, removed once the store holds the row.
    pub(super) path: PathBuf,
    /// The dead run's own lock, released once its journal is gone.
    pub(super) lock: Option<RunLock>,
}

/// The dead runs one sweep has read, waiting for one store write and then their files'
/// removal: the store's row is durable before the journal that proves it is removed.
#[derive(Default)]
pub(super) struct EvidenceWindow {
    /// The drafts not yet written.
    drafts: Vec<Draft>,
    /// The journal bytes they hold.
    bytes: usize,
}

impl EvidenceWindow {
    /// Holds `draft`; `true` when the window is full and must be written first.
    pub(super) fn hold(&mut self, draft: Draft) -> bool {
        self.bytes = self.bytes.saturating_add(draft.journal.len());
        self.drafts.push(draft);
        self.bytes >= EVIDENCE_BATCH_BYTES
    }

    /// Writes the window's evidence in one store transaction, then removes each journal and
    /// releases its lock. A file that cannot be removed stays a journal for the next start;
    /// the next start finds its row and only finishes the removal.
    ///
    /// # Errors
    ///
    /// The store's error when its rows cannot be written, the first removal or release
    /// fault after the rows are durable, and the clock's.
    pub(super) fn flush(
        &mut self,
        ledger: &Ledger,
        recovery: &mut Recovery,
    ) -> Result<(), ExecError> {
        if self.drafts.is_empty() {
            return Ok(());
        }
        let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
        let rows: Vec<KeptRun<'_>> = self
            .drafts
            .iter()
            .map(|draft| KeptRun {
                task_id: &draft.task_id,
                tenant: &draft.tenant,
                evidence: draft.evidence,
                journal: &draft.journal,
            })
            .collect();
        ledger.keep_evidence(&rows, clock.now())?;
        let mut failure = None;
        for draft in self.drafts.drain(..) {
            match std::fs::remove_file(&draft.path) {
                Ok(()) => recovery.set_aside = recovery.set_aside.saturating_add(1),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    recovery.set_aside = recovery.set_aside.saturating_add(1);
                }
                Err(error) => {
                    // Its row is the evidence already; the file waits for the next start.
                    failure.get_or_insert(ExecError::Journals(error));
                }
            }
            if let Some(lock) = draft.lock {
                let released = lock.release();
                if let Err(fault) = released {
                    failure.get_or_insert(fault);
                }
            }
        }
        self.bytes = 0;
        match failure {
            Some(fault) => Err(fault),
            None => Ok(()),
        }
    }
}

/// The journal byte ceiling one run's settings carry: the evidence read refuses a file past
/// the same ceiling the journal itself was opened under.
pub(super) fn evidence_limit(policy: &BTreeSet<Scope>) -> usize {
    crate::executor::gate::session_settings(policy).journal_bytes
}

/// The journal's bytes, read through the governed reader: a link, a device or a file past
/// the journal's own byte ceiling is refused rather than copied into the store.
pub(super) fn evidence_bytes(
    state: &Path,
    path: &Path,
    limit: usize,
) -> Result<Vec<u8>, std::io::Error> {
    let Some(name) = path.file_name() else {
        return Err(std::io::Error::other("a journal path names no file"));
    };
    // The runtime holds the ceiling as a `usize` and the reader bounds in `u64`.
    let bound = u64::try_from(limit).map_err(std::io::Error::other)?;
    read_bounded(&state.join(JOURNALS_DIR), Path::new(name), bound).map_err(|fault| match fault {
        ReadFault::Unreadable(cause) | ReadFault::Missing(cause) => cause,
        ReadFault::Symlink => std::io::Error::other("the journal is a symbolic link"),
        ReadFault::NotRegular { .. } => std::io::Error::other("the journal is not a regular file"),
        ReadFault::TooLarge { bytes } => std::io::Error::other(format!(
            "the journal holds {bytes} bytes, past the {bound}-byte ceiling"
        )),
    })
}

/// Reads the evidence a state directory kept as `<task>.recovered` or `<task>.refused` before
/// the store held it into the store, then removes each file. A file that cannot be read is
/// reported and stays for the next start; nothing a run left is dropped unrecorded.
pub(super) fn adopt_legacy(
    ledger: &Ledger,
    faults: &Faults,
    state: &Path,
    paths: Vec<PathBuf>,
    limit: usize,
) -> Result<(), ExecError> {
    let mut drafts = Vec::new();
    for path in paths {
        let (Some(task_id), Some(evidence)) = (
            task_of(&path),
            match path.extension().and_then(std::ffi::OsStr::to_str) {
                Some(super::RECOVERED_EXT) => Some(Evidence::Recovered),
                Some(super::REFUSED_EXT) => Some(Evidence::Refused),
                _ => None,
            },
        ) else {
            continue;
        };
        match evidence_bytes(state, &path, limit) {
            Ok(journal) => drafts.push((task_id, evidence, journal, path)),
            Err(fault) => faults.emit(Fault::RecoveryKept {
                entry: path,
                refused: format!("its evidence file cannot be read: {fault}"),
            }),
        }
    }
    if drafts.is_empty() {
        return Ok(());
    }
    let rows: Vec<KeptRun<'_>> = drafts
        .iter()
        .map(|entry| KeptRun {
            task_id: &entry.0,
            // A file from before the store named no tenant: it answers whichever retry
            // derives its id (another tenant's row stays out, CWE-639).
            tenant: "",
            evidence: entry.1,
            journal: &entry.2,
        })
        .collect();
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    ledger.keep_evidence(&rows, clock.now())?;
    let mut failure = None;
    for (_task_id, _evidence, _journal, path) in drafts {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                failure.get_or_insert(ExecError::Journals(error));
            }
        }
    }
    match failure {
        Some(fault) => Err(fault),
        None => Ok(()),
    }
}
