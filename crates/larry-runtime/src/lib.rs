//! The Larry runtime: the lowest invariant, made executable.
//!
//! `larry-contracts` defines the typed command/event/effect algebra and the run-state model
//! (spec C02); this crate drives it: the deterministic tick, the bounded journal, the admission
//! and authorization gate, the effect lifecycle and replay. Three invariants, each falsifiable:
//!
//! 1. **The journal is authoritative (D04).** State is a fold over recorded facts;
//!    [`runtime::replay`] rebuilds a projection from a journal alone.
//! 2. **No dispatch without a durable intent and a recorded authorization.** The intent is
//!    journaled before the owner is called, with its pinned authorization inputs, so a crash in
//!    the dispatch window leaves the effect *reserved* ("may have happened").
//! 3. **Replay is bit-identical (R71, E55).** [`projection::replay_authorizations`] re-derives
//!    each decision from its recorded snapshots and reports divergence explicitly.
//!
//! Freshness is not reproducibility (R87, D48, E71): [`gate`] is the pure, replayable half;
//! [`RevocationFence`] is the live half (security epoch, withdrawn operations, offline exposure
//! bound), consulted where an effect reaches its owner. A stale epoch, a named revocation or a
//! spent offline allowance refuses the reach and leaves the effect open.
//!
//! No canonical owner is integrated: [`owner::EffectOwner`] has only the doubles in
//! `owner::fixture` (tests or the `fixture` feature), and nothing contacts a network.
//! [`journal::Journal::open`] is a bounded `RecordJournal` file that survives kill -9 (larry#75);
//! [`journal::Journal::new`] is memory-only. The tick reads one `Clock` sample (E30, larry#74).

#![forbid(unsafe_code)]

#[cfg(test)]
#[path = "../../../tests/support/admitted.rs"]
mod admitted;
pub mod consumer;
pub mod error;
pub mod gate;
pub mod journal;
pub mod owner;
pub mod payload;
pub mod projection;
pub mod protocol;
pub mod runtime;

mod fence;

pub use fence::{FenceError, FenceRefusal, RevocationFence};
pub use runtime::instant::live_clock;

/// Maximum admitted commands not yet reduced before the door applies
/// backpressure (Cell 05: 256 descriptors, no silent drop).
pub const MAX_READY_WORK: usize = 256;

/// Maximum journal entries before an append is refused (Cell 05: bounded
/// retained data, explicit overflow behaviour).
pub const MAX_JOURNAL_ENTRIES: usize = 65_536;

/// The default byte quota of a journal's retained entries, decoded: a quarter of
/// Cell 05's 512 MiB steady bound for a control-plane process, which is 2 KiB for
/// each entry at the default entry ceiling (larry#764).
pub(crate) const DEFAULT_JOURNAL_BYTES: usize = 134_217_728;

/// The largest byte quota a host may set: Cell 05's 1 GiB control-plane peak.
/// `RuntimeSettings::validate` refuses more with `BadSetting`.
pub(crate) const MAX_JOURNAL_BYTES: usize = 1_073_741_824;

/// Maximum runs the projection tracks.
pub const MAX_TRACKED_RUNS: usize = 1_024;

/// The largest journal entry ceiling a host may set: `RuntimeSettings::validate`
/// refuses more with `BadSetting`, in `Runtime::new` and in `restore`, so no
/// setting can name a bound the runtime cannot hold (larry#333).
pub(crate) const MAX_JOURNAL_CAPACITY: usize = 1_048_576;

/// The largest run-table ceiling a host may set, refused past it the same way
/// [`MAX_JOURNAL_CAPACITY`] is (larry#333).
pub(crate) const MAX_RUN_CAPACITY: usize = 65_536;

/// The largest tenant count a host may declare (larry#333): every shared cap is
/// divided by it, so one tenant always keeps at least one slot of each.
pub(crate) const MAX_TENANTS: usize = 65_536;

/// The default ceiling on pending questions (Cell 05 bounds), and the largest
/// value a host may configure: `RuntimeSettings::validate` refuses more with
/// `BadSetting`, in `Runtime::new` and in `restore` (larry#295).
pub(crate) const MAX_PENDING_QUESTIONS: usize = 256;

/// The default ceiling on the grants one display may offer, and the most a
/// host may configure: the scan is a declared work bound, so a setting can
/// lower it and never raise it.
pub(crate) const MAX_DISPLAY_GRANTS: usize = 64;

/// The most a host may declare two correct clocks to disagree. A declaration
/// longer than this would outlive the leases it judges.
pub(crate) const MAX_SKEW_BOUND: std::time::Duration = std::time::Duration::from_secs(60);

/// The default admission lease: how long authority minted at one instant
/// stands. Admission and dispatch happen inside one owner call, so the lease
/// only has to outlive the tick (larry#164, larry#212).
pub(crate) const DEFAULT_ADMISSION_LEASE: std::time::Duration = std::time::Duration::from_secs(60);

/// The longest admission lease a host may configure: one hour, so a lease can
/// never stand in for a standing entitlement.
pub(crate) const MAX_ADMISSION_LEASE: std::time::Duration = std::time::Duration::from_secs(3_600);

/// The default question horizon: how far past its asking a question may expire
/// (larry#867). A week covers a person away over a weekend.
pub(crate) const DEFAULT_QUESTION_HORIZON: std::time::Duration =
    std::time::Duration::from_secs(604_800);

/// The longest question horizon a host may configure: thirty days. Past it one
/// tenant could park its share of the pending set until the next retirement.
pub(crate) const MAX_QUESTION_HORIZON: std::time::Duration =
    std::time::Duration::from_secs(2_592_000);

/// Maximum pending commands one tick may reduce, so a single tick is bounded
/// work regardless of how many are pending.
pub const MAX_RUNS_PER_TICK: usize = 64;

/// Maximum recorded effects per run.
pub const MAX_EFFECTS_PER_RUN: usize = 64;

/// Maximum mutating reaches permitted between authentications (R87, D48,
/// E71).
///
/// The bound is one tick's worth: it equals [`MAX_RUNS_PER_TICK`], the most
/// effects a single tick can admit, so a host that authenticates once per tick
/// never meets it and a host that stops gets one more tick's worth, then none.
/// Offline exposure is counted, never timed: a rolled-back clock cannot
/// recharge a count.
pub const MAX_OFFLINE_DISPATCHES: u32 = 64;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_match_the_specification_cell_05() {
        // The Cell 05 numbers are retyped so a moved bound fails here. These are the
        // defaults of `RuntimeSettings`, and a host may lower them (larry#212).
        assert_eq!(MAX_READY_WORK, 256);
        assert_eq!(MAX_RUNS_PER_TICK, 64);
        assert_eq!(MAX_PENDING_QUESTIONS, 256);
        assert_eq!(MAX_DISPLAY_GRANTS, 64);
        assert_eq!(MAX_SKEW_BOUND, std::time::Duration::from_secs(60));
        assert_eq!(DEFAULT_ADMISSION_LEASE, std::time::Duration::from_secs(60));
        assert_eq!(MAX_ADMISSION_LEASE, std::time::Duration::from_secs(3_600));
        assert_eq!(
            usize::try_from(MAX_OFFLINE_DISPATCHES),
            Ok(MAX_RUNS_PER_TICK)
        );
        const { assert!(MAX_EFFECTS_PER_RUN < MAX_JOURNAL_ENTRIES) };
    }
}
