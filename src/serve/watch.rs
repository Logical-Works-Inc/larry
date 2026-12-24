//! What a running host does when its store is put back under it by hand (larry#1052, ADR 0269).
//! The authenticator reads a snapshot and no file, so without a look of its own the host would
//! admit a key the copy lacks until the next SIGHUP. `larry restore` is refused beside a host;
//! this watch is for the copies nobody asked larry about.

use std::path::Path;
use std::sync::RwLock;

use super::Keys;
use crate::executor::{ExecError, Stamp, probe, stamps};

/// How often a running host looks at its store.
#[cfg(unix)]
pub(super) const STORE_WATCH: std::time::Duration = std::time::Duration::from_secs(1);

/// The running host's watch over its store (larry#1052).
pub(super) struct StoreWatch<'a> {
    /// The state directory.
    state: &'a str,
    /// The file and its log when they were last judged.
    seen: Option<(Stamp, Option<Stamp>)>,
    /// Whether the last look could not open the store.
    failed: bool,
}

impl<'a> StoreWatch<'a> {
    /// A watch over the store in `state`, which has looked at nothing yet.
    pub(super) const fn new(state: &'a str) -> Self {
        Self {
            state,
            seen: None,
            failed: false,
        }
    }

    /// Whether the keys in `snapshot` came from a store that is no longer there: an older copy
    /// was put back, or one was written over in place. The store is opened only when its file or log
    /// changed since it was last judged, and one that cannot be opened twice in a row admits
    /// no one, as a failed reload does.
    pub(super) fn went_back(&mut self, snapshot: &RwLock<Keys>) -> bool {
        let database = Path::new(self.state).join("executor.db");
        if !database.exists() {
            return false;
        }
        // A store with no stamp is never taken for one already judged.
        let now = stamps(&database).ok();
        if now.is_some() && self.seen == now {
            return false;
        }
        let Ok(loaded) = snapshot.read().map(|keys| keys.epoch) else {
            return false;
        };
        let failed_before = std::mem::replace(&mut self.failed, false);
        let went_back = match probe(&database) {
            Ok(now) => loaded.left_by(now),
            Err(ExecError::StoreOverwritten { .. }) => true,
            Err(_) if failed_before => true,
            Err(_) => {
                self.failed = true;
                return false;
            }
        };
        self.seen = now;
        went_back
    }
}

/// Seeded looks at a store changed by its own commands and by copies.
#[cfg(all(test, unix))]
#[path = "sim_watch.rs"]
mod sim;
