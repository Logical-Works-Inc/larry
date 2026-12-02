//! The Larry runtime: the lowest invariant, made executable.
//!
//! The specification's C02 work package defines a typed command/event/effect
//! contract and a finite run-state model, and `larry-contracts` implements
//! that algebra purely. This crate is the thing that *drives* it: the
//! deterministic tick, the bounded journal, the admission and authorization
//! gate, the effect lifecycle and replay.
//!
//! Three invariants hold the whole crate up, and each is falsifiable from
//! outside:
//!
//! 1. **The journal is authoritative (D04).** State is a fold over recorded
//!    facts. [`runtime::replay`] rebuilds a projection from a journal alone
//!    and consults no live state, so recovery is a re-fold and a projection is
//!    never a source of truth.
//! 2. **Nothing is dispatched without a durable intent and a recorded
//!    authorization.** The intent is written to the journal before the owner
//!    is called, and it carries the pinned authorization inputs, so a crash
//!    inside the dispatch window leaves the effect reading as *reserved* —
//!    "may have happened" — never as a non-event. `EventKind` has no
//!    "dispatched" variant and this crate does not invent one.
//! 3. **Replay is bit-identical (R71, E55).** Every recorded authorization
//!    carries its own pinned snapshots, so
//!    [`projection::replay_authorizations`] re-derives each decision from its
//!    own inputs and reports divergence explicitly rather than passing
//!    silently.
//!
//! ## Freshness is not reproducibility (R87, D48, E71)
//!
//! Recording a decision is not the same as being entitled to act on it
//! later, so authorization is deliberately two things. [`gate`] is the
//! reproducible half: pure, pinned, replayable. [`RevocationFence`] is the
//! fresh half: live host state holding the security epoch, the withdrawn
//! operations and the offline exposure bound, consulted at the single point
//! where an effect reaches its owner to change something. Replaying the
//! journal re-derives the decision bit-identically; it never re-authorizes
//! the reach. A stale epoch, a named revocation or a spent offline allowance
//! refuses the reach and leaves the effect visibly open rather than
//! inventing a disposition for it.
//!
//! ## What this crate does not claim
//!
//! It integrates **no** canonical owner. Effects go through
//! [`owner::EffectOwner`], whose only implementations here are the
//! deterministic doubles in `owner::fixture`, compiled only for tests or under
//! the opt-in `fixture` feature so no shipped build carries one. Nothing in this crate
//! contacts Moo, Sentinel, Nova, Logical-DB, Secure-Authority or a network.
//! The memory hold is intact. A journal from [`journal::Journal::open`] is a
//! bounded `lgwks_bot::kernel::journal::RecordJournal` file that survives a kill -9
//! (larry#75); [`journal::Journal::new`] stays memory-only. P1–P8 remain
//! proof obligations.
//!
//! ## The ECS seam
//!
//! [`projection::ProjectionBackend`] is the seam for an ECS view. ECS driving
//! the runtime is the Director's intent (2026-10-26), not an open question:
//! the fold drifted to a `BTreeMap` and the ECS world became an optional seam.
//! The way back is the lgwks_bot ECS world, row by row in larry#68, with every
//! rule in `INVARIANTS.md` green before and after. Until then the only
//! implementation is [`projection::FoldProjection`], which uses `BTreeMap`
//! throughout so no operation depends on hash iteration order.
//!
//! ## Module map
//!
//! - The tick's time source is `lgwks_bot::kernel::clock::Clock`, the estate's declared clock, read
//!   as elapsed time since the Unix epoch and sampled once per tick (E30, larry#74). A replay
//!   or a test places a virtual clock (`Clock::virtual_at`); a live host places a wall clock
//!   (`Clock::wall_at`), which follows monotonic time and so never reads earlier than it did.
//! - [`journal`] — the bounded, append-only authoritative record (D04).
//! - [`payload`] — the typed bodies of the closed event vocabulary.
//! - [`projection`] — the read view, the ECS seam and the replay report.
//! - [`gate`] — the pure authorization reducer and the boundary re-check.
//! - [`RevocationFence`] — dispatch-time freshness: epoch, revocation,
//!   offline bound, on one `lgwks_bot::broker` environment (larry#76). The
//!   module behind it is private and this crate re-exports
//!   the three types below rather than opening a fourth namespace; the host
//!   needs a control surface for the fence, not the ability to reach past it.
//! - [`owner`] — the canonical-owner trait and, for tests, its deterministic
//!   doubles.
//! - [`runtime`] — the tick, its stages and the typed report.
//! - [`error`] — every refused operation, with structured context.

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

/// The most a host may declare two honest clocks to disagree. A declaration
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
/// The bound is deliberately "one tick's worth": it equals
/// [`MAX_RUNS_PER_TICK`], the most effects a single tick can admit, so a host
/// that authenticates once per tick never meets the bound, while a host that
/// stops authenticating gets exactly one more tick's worth of effects out and
/// then no more. Offline exposure is counted, never timed — a suspended
/// process resumes with a staler fence, not a fresher one, and a rolled-back
/// clock cannot recharge a count.
pub const MAX_OFFLINE_DISPATCHES: u32 = 64;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_match_the_specification_cell_05() {
        // Retyping the Cell 05 numbers here is deliberate: if a bound moves,
        // this test is the place the change has to be justified. These are the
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
