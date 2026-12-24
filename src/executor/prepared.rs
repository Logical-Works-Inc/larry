//! What one run prepares: the opened ledger, the selected tenant and the key
//! the run seals under (larry#211 part B).

use crate::contracts::ids::TenantId;
use lgwks_std::sign::SecretKey;

use super::journal_key::HostKey;
use super::rlimit::CommandLimits;
use super::{ExecError, Ledger, Seal, Settings, recovery, sweep};

/// The opened ledger, the selected tenant and the key the run seals under.
pub(crate) struct Prepared {
    /// The state directory's store.
    pub(crate) ledger: Ledger,
    /// The tenant this run executes as.
    pub(crate) tenant: TenantId,
    /// The hex text every ledger row of this tenant carries.
    pub(crate) tenant_text: String,
    /// The active receipt key id this run seals under.
    pub(crate) seal_id: i64,
    /// The secret that seals.
    pub(crate) seal_key: SecretKey,
    /// The tenant's row: what every command of this run may use (larry#499).
    pub(super) limits: CommandLimits,
    /// Whether this start was the host's first, so it swept and recovered every leftover.
    pub(super) swept_here: bool,
}

impl Prepared {
    /// The seal every report of this run carries: the selected tenant's active
    /// key under its id, so a remote caller verifies under the tenant that ran it
    /// (larry#211).
    pub(crate) fn seal(&self) -> Seal<'_> {
        Seal {
            id: self.seal_id,
            key: &self.seal_key,
        }
    }
}

/// What every run does first: opens the ledger and the tenant's receipt key, reaps the process
/// groups of the commands and clones a killed executor left and undoes the patches it left half
/// written. The host's first start also sweeps dead workspaces and settles every journal left
/// before anything new runs (larry#75); its later starts read neither, so a task's start does not
/// grow with leftover state (larry#500). A run is live while a process holds its journal's lock, so no sweep and
/// no recovery reaps a concurrent run's evidence, and neither asks for a process id
/// (larry#182 defect 3).
///
/// The key is minted here, on the run path, at most key id 1 on first use: the
/// read-only lookups behind `larry key` and `larry verify` never mint (larry#211).
/// Its seed is derived from the host key and never stored, so a host key that
/// cannot be used refuses the run before anything else is read (larry#501).
pub(crate) fn prepare(settings: &Settings) -> Result<Prepared, ExecError> {
    let ledger = settings.ledger()?;
    let tenant = settings.tenant();
    let tenant_text = settings.tenant_text().to_owned();
    let host = settings.host_key()?;
    let (seal_id, seal_key) = ledger.signing_key_for(host, &tenant_text)?;
    // Read before any clone or model call: a damaged row runs nothing (larry#499).
    let limits = ledger.command_limits(&tenant_text)?;
    // The one clock the reap's group waits read, built the way the gate builds its own, so a
    // host whose clock reads before the epoch refuses with nothing reaped (larry#268, larry#308).
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    let state = settings.state_dir.as_path();
    ledger.reap(&clock, |task| Ok(recovery::run_held(state, task)))?;
    #[cfg(unix)]
    super::clones::reap(&clock, state, |task| recovery::run_held(state, task))?;
    // A patch a dead run left half written is given back before anything new
    // reads or runs in its folder (larry#640).
    super::patch::undo::recover(&ledger, state)?;
    // Held across the sweep, so a run beside the first start waits until the leftovers are
    // settled; a start that fails leaves it unset and the next one tries again (larry#500).
    // The flag is one bool written last, so a holder that died left it as it was.
    let mut swept = match settings.swept.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let swept_here = !*swept;
    if swept_here {
        settle_leftovers(settings, &ledger, host)?;
        *swept = true;
    }
    drop(swept);
    Ok(Prepared {
        ledger,
        tenant,
        tenant_text,
        seal_id,
        seal_key,
        limits,
        swept_here,
    })
}

/// Sweeps the dead workspaces and recovers the journals a killed executor left.
fn settle_leftovers(settings: &Settings, ledger: &Ledger, host: &HostKey) -> Result<(), ExecError> {
    let state = settings.state_dir.as_path();
    let policy = &settings.policy;
    let faults = settings.faults();
    // The key was read before any journal is, so one that cannot be used refuses
    // the run with every journal where it was (larry#487).
    let key = host.for_start(state)?;
    for fault in sweep(faults, state, &ledger.live_tasks()?, |task| {
        recovery::journal_live(state, policy, &key, task)
    })? {
        fault.report(faults);
    }
    // A journal kept for the next start may still be unkeyed, so the adoption
    // goes on until a recovery keeps none.
    if recovery::recover(faults, state, policy, &key, ledger)?
        .kept
        .is_empty()
    {
        key.end_adoption()?;
    }
    // The marks of state directories that are gone are housekeeping, not
    // evidence: one bounded prune a start, so the key file's directory stops
    // growing forever (larry#913, ADR 0256).
    key.prune_lost()?;
    Ok(())
}
