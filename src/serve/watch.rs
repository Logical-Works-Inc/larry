//! What a running host sees when it looks at its store. The authenticator reads a snapshot and no
//! file, so without a look of its own the host would admit a key that an older copy, put back by
//! hand, lacks until the next SIGHUP (larry#1052, ADR 0269). `larry restore` is refused beside a
//! host; this watch is for the copies nobody asked larry about. It sees a key command too, which
//! Windows has no signal for (larry#1091, ADR 0275).

use std::path::Path;
use std::sync::RwLock;

use super::Keys;
use crate::executor::{ExecError, Stamp, probe, stamps};

/// How often a running host looks at its store.
pub(super) const STORE_WATCH: std::time::Duration = std::time::Duration::from_secs(1);

/// What a look says of the store the keys in the snapshot came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Seen {
    /// It is there with the keys that were read, or a look could not tell yet.
    Same,
    /// It is there, and a key command changed its keys since they were read.
    Changed,
    /// It is no longer there: an older copy was put back, or one was written over in place.
    Replaced,
}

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

    /// What became of the store the keys in `snapshot` came from. It is opened only when its file or
    /// log changed since it was last judged. Windows gives no time that says so, and there it is opened
    /// at every look (ADR 0274). One that cannot be opened twice in a row admits no one, as a failed
    /// reload does.
    pub(super) fn look(&mut self, snapshot: &RwLock<Keys>) -> Seen {
        let database = Path::new(self.state).join("executor.db");
        if !database.exists() {
            return Seen::Same;
        }
        // A store with no stamp is never taken for one already judged.
        let now = stamps(&database).ok();
        if now.is_some() && self.seen == now {
            return Seen::Same;
        }
        let Ok(loaded) = snapshot.read().map(|keys| keys.epoch) else {
            return Seen::Same;
        };
        let failed_before = std::mem::replace(&mut self.failed, false);
        let seen = match probe(&database) {
            Ok(now) if loaded.left_by(now) => Seen::Replaced,
            Ok(now) if now != loaded => Seen::Changed,
            Ok(_) => Seen::Same,
            Err(ExecError::StoreOverwritten { .. }) => Seen::Replaced,
            Err(_) if failed_before => Seen::Replaced,
            Err(_) => {
                self.failed = true;
                return Seen::Same;
            }
        };
        self.seen = now;
        seen
    }
}

/// Seeded looks at a store changed by its own commands and by copies.
#[cfg(test)]
#[path = "sim_watch.rs"]
mod sim;
