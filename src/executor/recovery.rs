//! The recovery of the task journals a killed executor left (larry#75,
//! larry#182 defect 3).
//!
//! Each task's runtime journal is `journals/<task>.journal` under the state
//! directory. A file the executor returns from is removed; one a killed
//! executor left is recovered by the next start: replayed (a torn tail taken
//! back), restored with an owner that reaches nothing, ticked once so the
//! reservation it proves settles as `OutcomeUnknown` under `RequiresHuman`, and
//! kept as evidence in the store's `run_evidence` table, under the tenant's row,
//! byte and day quota (larry#502, ADR 0257). The journals directory then holds
//! only a live run's journal and lock, so a host whose runs keep dying does not
//! collect one file for each of them.
//!
//! Liveness is the run's file lock, never a process id: a task name is one
//! canonical UUID text that a container cannot reuse, so no pid can
//! claim another run's evidence (larry#182 defect 3). Recovery's owner reaches
//! nothing, so a recovered task's body never runs again.
//!
//! Every journal is opened under the host key for the task its name is
//! (larry#487), so one that was rewritten or moved is refused, never replayed.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::contracts::authority::Scope;
use crate::contracts::binding::{BindingError, ResolvedEffect};
use crate::contracts::effect::{EffectIntent, EffectOutcome};
use crate::contracts::ids::TenantId;
use crate::runtime::error::RuntimeError;
use crate::runtime::owner::{EffectOwner, validate_proof};
use crate::runtime::projection::{FoldProjection, ProjectionBackend};
use crate::runtime::{RuntimeSettings, restore};
use lgwks_runtime::kernel::cap::{Auth, Cap};
use lgwks_runtime::kernel::clock::Clock;
use lgwks_runtime::kernel::journal::JournalError;

use super::ExecError;
use super::gate::{lease_start, session_settings, with_expiry};
use super::journal_key::HostKey;
use super::ledger::Ledger;
use super::ledger::evidence::Evidence;
use crate::faults::{Fault, Faults};

/// The directory under the state directory that holds the task journals.
pub(super) const JOURNALS_DIR: &str = "journals";
/// The extension of a running task's journal.
const JOURNAL_EXT: &str = "journal";
/// The extension a journal was kept under before the store held the evidence: a state
/// directory this build upgrades reads them into the store once, then removes them
/// (larry#502).
const RECOVERED_EXT: &str = "recovered";
/// The extension a refused journal was kept under before the store held the evidence.
const REFUSED_EXT: &str = "refused";
/// The most journals one start recovers, fewest failed attempts first; the rest
/// wait for the next start, so a backlog never stalls a task without bound.
const MAX_RECOVERED: usize = 1024;

/// The extension of a run's liveness lock (larry#456).
const LOCK_EXT: &str = "lock";

/// The journal file of `task_id` under `state`.
pub(super) fn journal_path(state: &Path, task_id: &str) -> PathBuf {
    state
        .join(JOURNALS_DIR)
        .join(format!("{task_id}.{JOURNAL_EXT}"))
}

/// A run's liveness lock, `<task>.lock`, held from before its journal exists until after
/// the run removes it (larry#456). The journal's own lock cannot say this alone: between a
/// run creating its journal and locking it, another executor's recovery could take the
/// journal, and a run that dropped its journal's lock before removing it left a window where
/// recovery set a finished run aside. A run removes its lock file last; nobody else creates
/// or removes one, so a lock taken on a file another run still holds is always refused.
pub(super) struct RunLock {
    /// The locked file; dropping it releases the lock.
    file: std::fs::File,
    /// Where it lives, removed by the run that made it.
    path: PathBuf,
}

impl RunLock {
    /// The run's own lock, created and taken before its journal is opened; `None` when a live
    /// run with this id already holds it (a keyed retry while the first still runs).
    pub(super) fn take(state: &Path, task_id: &str) -> Result<Option<Self>, ExecError> {
        let path = journal_path(state, task_id).with_extension(LOCK_EXT);
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        let file = open_lock(&mut options, &path).map_err(ExecError::Journals)?;
        Self::held(file, path).map_err(ExecError::Journals)
    }

    /// Looks at another run's lock, never creating it. A lock that cannot be opened or tried
    /// is an error, which proves nothing about the run (larry#591).
    fn probe(journal: &Path) -> std::io::Result<Probe> {
        let path = journal.with_extension(LOCK_EXT);
        match open_lock(std::fs::OpenOptions::new().write(true), &path) {
            Ok(file) => Ok(match Self::held(file, path)? {
                Some(guard) => Probe::Free(guard),
                None => Probe::Live,
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Probe::NoLock),
            Err(error) => Err(error),
        }
    }

    /// `file` locked without waiting, or `None` when another process holds it. A lock won on a
    /// file its holder has since removed holds nothing, because the next run makes a new file
    /// at that path, so it is `None` too (larry#834).
    fn held(file: std::fs::File, path: PathBuf) -> std::io::Result<Option<Self>> {
        match file.try_lock() {
            Ok(()) => {
                if !still_named(&file, &path)? {
                    return Ok(None);
                }
                Ok(Some(Self { file, path }))
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }

    /// Ends the run: its lock file is removed while still held, then released.
    pub(super) fn release(self) -> Result<(), ExecError> {
        let removed = match std::fs::remove_file(&self.path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(ExecError::Journals(error))
            }
            _ => Ok(()),
        };
        drop(self.file);
        removed
    }
}

/// Whether `path` still names the file `file` holds open: same device, same inode.
#[cfg(unix)]
fn still_named(file: &std::fs::File, path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let open = file.metadata()?;
    match std::fs::metadata(path) {
        Ok(named) => Ok((named.dev(), named.ino()) == (open.dev(), open.ino())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// No device and inode here to compare, so no lock is taken for held (larry#962).
#[cfg(not(unix))]
fn still_named(_file: &std::fs::File, _path: &Path) -> std::io::Result<bool> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// What a look at another run's lock found.
enum Probe {
    /// A live process holds it, so the run is live.
    Live,
    /// The run made no lock file.
    NoLock,
    /// It was free; this guard holds it now.
    Free(RunLock),
}

/// Opens a lock file without waiting. A FIFO left at a lock's path would hold the start until
/// a reader came, so it is an open error like a directory or a closed mode (larry#591).
fn open_lock(options: &mut std::fs::OpenOptions, path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let nonblock = rustix::fs::OFlags::NONBLOCK.bits();
        options.custom_flags(i32::try_from(nonblock).map_err(std::io::Error::other)?);
    }
    options.open(path)
}

/// Whether `task_id`'s run may still be live, so no start-up reap may signal its recorded
/// process groups (larry#456). Only a lock that is free, or was never made, says the run is
/// gone: one that cannot be opened proves nothing (larry#591), and [`recover`] reports it.
pub(super) fn run_held(state: &Path, task_id: &str) -> bool {
    !matches!(
        RunLock::probe(&journal_path(state, task_id)),
        Ok(Probe::NoLock | Probe::Free(_))
    )
}

/// Whether another executor still holds `task_id`'s journal, so its evidence is
/// live and must be left alone. The journal file's lock is the estate's own proof
/// of a live writer (`lgwks_runtime::kernel::journal::JournalError::Locked`), so liveness needs
/// no process id at all: the name is one canonical UUID text that a container
/// cannot reuse (larry#182 defect 3).
///
/// A run whose journal the store or a replay refuses, or that cannot be opened for
/// any reason other than its lock, is nobody's: it is not live, and the recovery
/// sets its evidence aside. The workspace sweep asks this before it removes a
/// run's workspace, so a live run keeps it between its clone and its first
/// command (larry#182 defect 3).
///
/// # Errors
///
/// [`ExecError::Journals`] when the path cannot be stat'ed, and [`ExecError::Journal`]
/// when the lock cannot be probed: an unknown liveness is never reported as dead
/// (larry#334).
pub(super) fn journal_live(
    state: &Path,
    policy: &BTreeSet<Scope>,
    key: &HostKey,
    task_id: &str,
) -> Result<bool, ExecError> {
    live_between(state, policy, key, task_id, || Ok(()))
}

/// [`journal_live`], with `between` run right after the probe's first read of the directory:
/// the seam a simulation finishes the run at (larry#460).
fn live_between(
    state: &Path,
    policy: &BTreeSet<Scope>,
    key: &HostKey,
    task_id: &str,
    between: impl FnOnce() -> Result<(), ExecError>,
) -> Result<bool, ExecError> {
    let path = journal_path(state, task_id);
    // The run's own lock first: probing its journal while it starts would take that lock from
    // it (larry#456). The guard is held across the journal probe and then dropped, never removed.
    let probed = RunLock::probe(&path).map_err(ExecError::Journals)?;
    between()?;
    let _guard = match probed {
        Probe::Live => return Ok(true),
        Probe::NoLock => None,
        Probe::Free(guard) => Some(guard),
    };
    // The journal's existence only under the guard: a run removes its journal before it releases
    // its lock, so a journal gone now stays gone, and the open below never makes an empty one in
    // a finished run's place for the next start to set aside (larry#460).
    if !path.try_exists().map_err(ExecError::Journals)? {
        return Ok(false);
    }
    let capacity = session_settings(policy).journal_capacity;
    match key.open(&path, capacity) {
        Err(RuntimeError::Durable(JournalError::Locked { .. })) => Ok(true),
        Ok(_) => Ok(false),
        // A probe that fails for any other reason proves nothing about the run, so it
        // is its own typed answer rather than "dead" (larry#334).
        Err(cause) => Err(ExecError::Journal(cause)),
    }
}

/// The denial line a retry is answered with when `task_id`'s run already has evidence this
/// state directory kept in its store: the journal a killed executor left, recovered as
/// unknown or refused when its bytes were refused. A retry that derives this run id is
/// answered from that row and never runs the body again, because the earlier run's outcome
/// is exactly what nobody observed (larry#182 defect 3, larry#394, larry#502).
///
/// # Errors
///
/// [`ExecError::Sql`] when the store cannot be read, so an unreadable store is never read
/// as an absent row (larry#334).
pub(super) fn recovered_evidence(
    ledger: &Ledger,
    tenant: &str,
    task_id: &str,
) -> Result<Option<&'static str>, ExecError> {
    Ok(ledger.evidence(tenant, task_id)?.map(Evidence::line))
}

/// Whether anything of `task_id`'s run still stands among the journals: the journal itself
/// or the evidence the store keeps of it.
///
/// # Errors
///
/// [`ExecError::Journals`] when the journal cannot be stat'ed, and the store's error when
/// its rows cannot be read.
pub(super) fn stands(
    ledger: &Ledger,
    state: &Path,
    tenant: &str,
    task_id: &str,
) -> Result<bool, ExecError> {
    let journal = journal_path(state, task_id)
        .try_exists()
        .map_err(ExecError::Journals)?;
    Ok(journal || recovered_evidence(ledger, tenant, task_id)?.is_some())
}

/// The owner a recovered run is restored with. The task body died with the
/// executor that held it, so nothing here can reach the world: binding
/// resolves nothing and every reach is `Unknown`. A `RequiresHuman` effect
/// never asks it anything; it settles as unknown on the first tick.
struct Recovered;

impl EffectOwner for Recovered {
    fn resolve(&mut self, _intent: &EffectIntent) -> Result<Option<ResolvedEffect>, BindingError> {
        Ok(None)
    }

    fn dispatch_bound(
        &mut self,
        recovered_intent: &EffectIntent,
        authority: &Auth,
        required: &[Cap],
        _observed_at: SystemTime,
    ) -> Result<EffectOutcome, BindingError> {
        // The recovered run's body died with its executor: the bound reach
        // reads the proof like every owner, then answers unknown without
        // reaching the world. It never forwards to the unbound path.
        validate_proof(authority, required)?;
        Ok(unknown(recovered_intent))
    }

    fn dispatch(
        &mut self,
        intent: &EffectIntent,
        authority: &Auth,
        required: &[Cap],
        _observed_at: SystemTime,
    ) -> Result<EffectOutcome, BindingError> {
        validate_proof(authority, required)?;
        Ok(unknown(intent))
    }

    fn reconcile(&mut self, intent: &EffectIntent, _at: SystemTime) -> EffectOutcome {
        unknown(intent)
    }
}

/// The only truthful answer about an effect nobody here can observe.
const fn unknown(intent: &EffectIntent) -> EffectOutcome {
    EffectOutcome::Unknown {
        operation: intent.operation(),
    }
}

/// Replays, restores and ticks one journal a dead executor left, so the
/// reservation it proves is recorded as settled before the file is set aside, and answers
/// the tenant its journal named, `None` when it named none (larry#502).
///
/// `settings` and `clock` are the sweep's own, built once: every journal of one start is
/// recovered under one lease and one clock reading (larry#436), so a full window costs one
/// settings build rather than one for each of its 1,024 journals.
fn recover_journal(
    path: &Path,
    settings: &RuntimeSettings,
    clock: &Clock,
    key: &HostKey,
) -> Result<Option<TenantId>, RuntimeError> {
    let journal = key.open(path, settings.journal_capacity)?;
    let mut runtime =
        restore::<FoldProjection, _>(settings.clone(), Recovered, clock.clone(), journal)?;
    // `Recovered` reaches nothing, so this sweep is its own authority source: a command the dead
    // run never reduced is reduced, and its tenant named, with its outcome unknown (larry#1050).
    runtime
        .fence_mut()
        .authenticate(settings.security_epoch)
        .map_err(RuntimeError::from)?;
    runtime.tick()?;
    // A session's journal holds every run of that tenant, so the first it tracks names the
    // tenant of all of them; a journal that died before its first entry names none.
    let projection = runtime.projection();
    Ok(projection
        .runs()
        .keys()
        .next()
        .and_then(|run| projection.run_tenant(*run)))
}

/// Why one journal was left in place for the next start.
#[derive(Debug, lgwks_macros::Error)]
pub(super) enum KeptCause {
    /// Recovering it failed for a reason other than its bytes (larry#394).
    #[error("{0}")]
    Journal(#[source] RuntimeError),
    /// Its run lock cannot be opened or tried, so nothing says its run is gone (larry#591).
    #[error("run lock cannot be opened: {0}")]
    RunLock(#[source] std::io::Error),
    /// Its bytes cannot be read for the store: a link, a device or a file past the journal's
    /// own byte ceiling (larry#502).
    #[error("its journal cannot be read for the store: {0}")]
    Evidence(#[source] std::io::Error),
}

/// One journal the recovery left as `<task>.journal`, so the next start tries again.
#[derive(Debug)]
pub(super) struct KeptJournal {
    /// The journal left in place.
    pub(super) path: PathBuf,
    /// Why it could not be recovered now.
    pub(super) cause: KeptCause,
}

impl KeptJournal {
    /// Reports the journal as one typed event on the host's channel, in the shape the
    /// workspace sweep reports a kept entry (larry#334, larry#515).
    fn report(&self, faults: &Faults) {
        faults.emit(Fault::RecoveryKept {
            entry: self.path.clone(),
            refused: self.cause.to_string(),
        });
    }
}

/// What one recovery sweep did: how many journals it set aside, and the ones it kept.
#[derive(Debug, Default)]
pub(super) struct Recovery {
    /// Journals the store now holds evidence of, and whose file is gone.
    pub(super) set_aside: usize,
    /// Journals left as `<task>.journal`, each reported once, for the next start.
    pub(super) kept: Vec<KeptJournal>,
}

impl Recovery {
    /// Leaves `path` a journal and reports why, once.
    fn keep(&mut self, faults: &Faults, path: PathBuf, cause: KeptCause) {
        let kept = KeptJournal { path, cause };
        kept.report(faults);
        self.kept.push(kept);
    }
}

/// The evidence a recovery keeps in the store: one sweep's window and a state directory's
/// old evidence files, a file of the module (larry#502, ADR 0257).
mod evidence;
use evidence::{EvidenceWindow, adopt_legacy, evidence_bytes, evidence_limit};

/// Recovers every task journal a killed executor left under `state`, at most
/// [`MAX_RECOVERED`], ordered by the failed attempts `ledger` records and then by name: a
/// journal kept for a passing fault waits behind every one tried fewer times, so kept ones
/// never fill the window ahead of a fresh one and take turns among themselves (larry#866).
///
/// A journal another executor still holds is skipped: its run lock is the proof it is live.
/// A recovered journal's bytes go into the store as its run's evidence; one whose bytes the
/// store or the replay refuses ([`RuntimeError::refuses_the_record`]) goes in as refused
/// evidence, so a damaged file is evidence, never a reason every later task fails. Any other
/// fault (the device, a lock probe, an unopenable run lock, the clock, a setting, a capacity)
/// leaves the file a journal and is returned as one typed fault, so the next start recovers
/// it and a keyed retry still opens it rather than running the body again (larry#394,
/// larry#591).
///
/// Evidence a state directory kept as a file before the store held it (ADR 0257) is read
/// into the store and its file removed, once, so an upgraded host does not keep its old
/// pile forever.
///
/// # Errors
///
/// [`ExecError::Journals`] when the directory cannot be listed or a journal cannot be
/// removed, the store's errors, and the ledger's error when the attempts cannot be read or
/// written.
pub(super) fn recover(
    faults: &Faults,
    state: &Path,
    policy: &BTreeSet<Scope>,
    key: &HostKey,
    ledger: &Ledger,
) -> Result<Recovery, ExecError> {
    let mut recovery = Recovery::default();
    let listing = match std::fs::read_dir(state.join(JOURNALS_DIR)) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(recovery),
        Err(error) => return Err(ExecError::Journals(error)),
    };
    let mut paths: Vec<PathBuf> = listing
        .map(|entry| entry.map_err(ExecError::Journals).map(|entry| entry.path()))
        .collect::<Result<Vec<PathBuf>, ExecError>>()?;
    // The recovery's own open is the liveness proof, so a lock another executor
    // takes between the listing and the open is still respected.
    let legacy: Vec<PathBuf> = paths
        .iter()
        .filter(|path| {
            matches!(
                path.extension().and_then(OsStr::to_str),
                Some(RECOVERED_EXT | REFUSED_EXT)
            )
        })
        .cloned()
        .collect();
    adopt_legacy(ledger, faults, state, legacy, evidence_limit(policy))?;
    paths.retain(|path| path.extension() == Some(OsStr::new(JOURNAL_EXT)));
    let attempts = ledger.recovery_attempts()?;
    // A journal never tried has no row, and `None` sorts first.
    paths.sort_by_cached_key(|path| {
        let tried = task_of(path).and_then(|task| attempts.get(&task).copied());
        (tried, path.clone())
    });
    paths.truncate(MAX_RECOVERED);
    sweep_window(
        &mut recovery,
        ledger,
        state,
        faults,
        paths,
        Swept {
            policy,
            key,
            claimed: false,
        },
    )?;
    note_attempts(&recovery, state, ledger, attempts.into_keys())?;
    Ok(recovery)
}

/// The task a journal path names, as the ledger keys it.
fn task_of(path: &Path) -> Option<String> {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
}

/// Records one sweep in `ledger`: each journal it kept counts one more attempt, and each task
/// of `recorded` whose journal is gone (set aside, or settled since) loses its row.
fn note_attempts(
    recovery: &Recovery,
    state: &Path,
    ledger: &Ledger,
    recorded: impl Iterator<Item = String>,
) -> Result<(), ExecError> {
    let kept: Vec<String> = recovery
        .kept
        .iter()
        .filter_map(|kept| task_of(&kept.path))
        .collect();
    let mut gone = Vec::new();
    for task in recorded {
        if !journal_path(state, &task)
            .try_exists()
            .map_err(ExecError::Journals)?
        {
            gone.push(task);
        }
    }
    ledger.note_recovery(&kept, &gone)
}

/// What one start's sweep runs under: the host's policy and key, and whether the caller
/// already holds the run's own lock. A keyed retry holds its run's lock while it settles the
/// journal that run left, so the liveness probe would read its own lock as a live run and the
/// journal must be settled without one (larry#500).
#[derive(Clone, Copy)]
struct Swept<'a> {
    /// The host's policy, which bounds a journal's bytes and its hold gate.
    policy: &'a BTreeSet<Scope>,
    /// The host's key, which opens each journal for the task its name is.
    key: &'a HostKey,
    /// Whether the caller already holds the run's own lock (larry#500).
    claimed: bool,
}

/// Recovers each journal of one start's window, in its order.
fn sweep_window(
    recovery: &mut Recovery,
    ledger: &Ledger,
    state: &Path,
    faults: &Faults,
    paths: Vec<PathBuf>,
    swept: Swept<'_>,
) -> Result<(), ExecError> {
    let limit = evidence_limit(swept.policy);
    // One clock and one lease for the whole window: every journal this start recovers is
    // settled on the timeline it was read at (larry#436).
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    let settings = with_expiry(session_settings(swept.policy), lease_start(&clock)?)
        .map_err(ExecError::Gate)?;
    let mut window = EvidenceWindow::default();
    for path in paths {
        // A live run holds its lock for its whole life; one that finished removed its journal
        // before its lock, so a journal gone once the lock is held settled on its own (larry#456).
        // A lock that cannot be opened keeps its journal and the sweep goes on (larry#591).
        let lock = match RunLock::probe(&path) {
            Ok(Probe::Live) if !swept.claimed => continue,
            Ok(Probe::Live | Probe::NoLock) => None,
            Ok(Probe::Free(guard)) => Some(guard),
            Err(fault) => {
                recovery.keep(faults, path, KeptCause::RunLock(fault));
                continue;
            }
        };
        if !path.try_exists().map_err(ExecError::Journals)? {
            continue;
        }
        // A listed journal always names its task; a caller that passed a path with no stem is
        // answered under the path's own text rather than dropped, so the sweep never stops.
        let task_id = match task_of(&path) {
            Some(task_id) => task_id,
            None => path.to_string_lossy().into_owned(),
        };
        // The journal is recovered first and read after: its bytes hold the tick that
        // settled the reservation, which is the evidence a later replay shows (larry#75).
        let (evidence, tenant) = match recover_journal(&path, &settings, &clock, swept.key) {
            Ok(tenant) => {
                let named = match tenant {
                    Some(tenant) => lgwks_std::hex::encode(tenant.as_bytes()),
                    None => String::new(),
                };
                (Evidence::Recovered, named)
            }
            Err(RuntimeError::Durable(JournalError::Locked { .. })) => continue,
            Err(refusal) if refusal.refuses_the_record() => (Evidence::Refused, String::new()),
            Err(cause) => {
                recovery.keep(faults, path, KeptCause::Journal(cause));
                continue;
            }
        };
        let journal = match evidence_bytes(state, &path, limit) {
            Ok(journal) => journal,
            Err(fault) => {
                recovery.keep(faults, path, KeptCause::Evidence(fault));
                continue;
            }
        };
        if window.hold(evidence::Draft {
            task_id,
            tenant,
            evidence,
            journal,
            path,
            lock,
        }) {
            window.flush(ledger, recovery)?;
        }
    }
    window.flush(ledger, recovery)
}

/// Recovers the one journal `task_id` left, on a host whose sweep ran at an earlier start: a
/// sibling that died since then left it, and a keyed retry must answer from it (larry#500). The
/// caller holds the run's lock, so no live run owns the file.
///
/// # Errors
///
/// [`ExecError::Journals`] when the journal cannot be stat'ed or removed, and the store's
/// error when its evidence cannot be written.
pub(super) fn settle_own(
    faults: &Faults,
    state: &Path,
    policy: &BTreeSet<Scope>,
    key: &HostKey,
    ledger: &Ledger,
    task_id: &str,
) -> Result<(), ExecError> {
    let path = journal_path(state, task_id);
    if path.try_exists().map_err(ExecError::Journals)? {
        let mut recovery = Recovery::default();
        sweep_window(
            &mut recovery,
            ledger,
            state,
            faults,
            vec![path],
            Swept {
                policy,
                key,
                claimed: true,
            },
        )?;
    }
    Ok(())
}

/// Seeded adversarial simulations of the recovery (larry#182 defect 3).
#[cfg(all(test, unix))]
#[path = "sim_recovery.rs"]
mod sim;
