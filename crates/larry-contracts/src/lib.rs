//! Typed contracts for the Larry runtime.
//!
//! The C02 work package of the Larry specification: the typed command/event/effect/terminal
//! contract, the finite run-state model, the pure-authorization replay surface and the
//! authority model (IDs R/D/E/C/A refer to `specification.md`). The algebra is pure;
//! persistence belongs to Logical-DB, never to a substitute store here.
//!
//! - [`ids`]: newtype identifiers over lgwks_std UUIDs and BLAKE3 content digests; distinct
//!   kinds are not interchangeable. A digest is framed per kind and written `v2:`.
//! - [`state`]: the finite run-state algebra and its total, pure transition function (Cell 04).
//! - [`event`]: recorded events with gap-free per-run sequencing and causal parents (E35).
//! - [`command`]: command envelopes; same identity and identical content is idempotent replay,
//!   same identity and different content is a typed conflict (E28).
//! - [`effect`]: effect intents, stable operation IDs, reconciliation strategies (R72),
//!   immutable terminal receipts and superseding resolutions.
//! - [`authority`]: grants, the attenuation equation and the effect-boundary re-validation
//!   (Cell 04, D07; P1 remains a proof obligation).
//! - [`replay`]: the pure authorization reducer and recorded-log replay (R71, D36, E55; P5
//!   remains a proof obligation).
//! - [`error`]: every typed failure variant the contract surface returns.
//! - [`workspace`]: bounded workspace projections and the shared Continue dispatch boundary.
//!
//! The `serde` cargo feature (on by default) rides the `lgwks_std/json` edge; no direct serde
//! dependency exists. A record whose constructor can refuse, or that holds a digest of its own
//! content, is decoded through that constructor (the private `decode` module).

#![forbid(unsafe_code)]

#[cfg(test)]
#[path = "../../../tests/support/admitted.rs"]
mod admitted;
pub mod authority;
pub mod binding;
pub mod command;
#[cfg(feature = "serde")]
mod decode;
pub mod effect;
pub mod error;
pub mod event;
#[cfg(test)]
mod fixture;
pub mod ids;
pub mod replay;
pub mod state;
pub mod workspace;
