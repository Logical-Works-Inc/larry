//! What the owner of a running task steers and hears: its cancel, and each
//! acceptance command as it finishes (larry#506, ADR 0165).

use super::ExecError;

/// A run's owner. The executor reads `cancelled` before each step, while the
/// model has not answered and while a command runs, and reports every finished
/// command to `ran`.
#[derive(Clone, Copy)]
pub(crate) struct Watch<'a> {
    /// Whether the owner has cancelled the run.
    pub(crate) cancelled: &'a dyn Fn() -> bool,
    /// Told `(finished, total)` after each acceptance command.
    pub(crate) ran: &'a dyn Fn(usize, usize),
}

/// The cancel of a run nobody can cancel.
fn never() -> bool {
    false
}

/// The progress of a run nobody watches.
fn unheard(_finished: usize, _total: usize) {}

impl Watch<'_> {
    /// A run with no owner to cancel it or hear it.
    pub(crate) fn unwatched() -> Watch<'static> {
        Watch {
            cancelled: &never,
            ran: &unheard,
        }
    }

    /// `Err(ExecError::Cancelled)` once the owner has cancelled.
    pub(super) fn check(&self) -> Result<(), ExecError> {
        match (self.cancelled)() {
            true => Err(ExecError::Cancelled),
            false => Ok(()),
        }
    }
}

/// Seeded simulations of a cancel at each step boundary (larry#506).
#[cfg(all(test, unix))]
#[path = "sim_watch.rs"]
mod sim;
