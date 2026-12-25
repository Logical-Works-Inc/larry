//! What stops `larry serve` and what wakes it (larry#88, larry#210, larry#1091): the signals of a
//! Unix system, the console's events on Windows, and on both a look at the store each second.

#[cfg(any(windows, test))]
use std::time::Duration;

use lgwks_runtime::rt::sync::CancellationToken;
#[cfg(any(windows, test))]
use lgwks_runtime::rt::time::timeout;

use super::{ServeError, Wake, watch};
#[cfg(windows)]
use crate::console::{Stopped, Stops};

/// How long a host whose console, session or system ends waits for the requests under way before it
/// says its totals. Windows kills it about five seconds after a console closed, and the line writer
/// may take two of them.
#[cfg(windows)]
const ENDING_GRACE: Duration = Duration::from_secs(2);

/// The signals `larry serve` watches, registered before the serving line is
/// written, so a stop sent as soon as it is read is never the default action.
/// SIGHUP re-reads the key store.
#[cfg(unix)]
pub struct Signals {
    /// SIGTERM: the orchestrator's stop.
    terminate: lgwks_runtime::rt::signal::unix::Signal,
    /// SIGINT: an operator's Ctrl-C.
    interrupt: lgwks_runtime::rt::signal::unix::Signal,
    /// SIGHUP: the operator's reload after `larry serve revoke`.
    hangup: lgwks_runtime::rt::signal::unix::Signal,
}

#[cfg(unix)]
impl std::fmt::Debug for Signals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Signals { terminate, interrupt, hangup }")
    }
}

#[cfg(unix)]
impl Signals {
    /// Register the three handlers on the process driver.
    pub(super) fn register() -> Result<Self, ServeError> {
        use lgwks_runtime::rt::signal::unix::{SignalKind, signal};
        Ok(Self {
            terminate: signal(SignalKind::terminate()).map_err(ServeError::Signal)?,
            interrupt: signal(SignalKind::interrupt()).map_err(ServeError::Signal)?,
            hangup: signal(SignalKind::hangup()).map_err(ServeError::Signal)?,
        })
    }

    /// Run `on_wake` on each SIGHUP and every [`watch::STORE_WATCH`] until SIGTERM, SIGINT or
    /// `done`, which the edge cancels once it stopped by itself.
    pub(super) fn wait(&mut self, done: &CancellationToken, mut on_wake: impl FnMut(Wake)) {
        // The runtime moved both off the crate root (crates#1016).
        lgwks_runtime::rt::runtime::block_on(async move {
            let mut serving = true;
            let mut looks = lgwks_runtime::rt::time::interval(watch::STORE_WATCH);
            while serving {
                lgwks_runtime::rt::select! {
                    _ = self.terminate.recv() => serving = false,
                    _ = self.interrupt.recv() => serving = false,
                    // A closed SIGHUP stream yields None: the pattern then disables this arm, so no reload loops.
                    Some(()) = self.hangup.recv() => on_wake(Wake::Reload),
                    _ = looks.tick() => on_wake(Wake::Look),
                    () = done.cancelled() => serving = false,
                }
            }
        });
    }

    /// Whether the totals are due before the requests under way end: never here, where nobody
    /// kills a host that drains.
    pub(super) const fn cut_short(&mut self, _done: &CancellationToken) -> bool {
        false
    }
}

/// The console's five events. Windows has no SIGHUP: there the look at the store takes up a key
/// command by itself.
#[cfg(windows)]
#[derive(Debug)]
#[non_exhaustive]
pub struct Signals {
    /// The events, kept until the host has drained.
    stops: Stops,
    /// Whether the console, the session or the system ends, so Windows kills the host soon.
    ending: bool,
}

#[cfg(windows)]
impl Signals {
    /// Register the handler on the process driver.
    pub(super) fn register() -> Result<Self, ServeError> {
        Ok(Self {
            stops: Stops::register().map_err(ServeError::Signal)?,
            ending: false,
        })
    }

    /// Run `on_wake` every [`watch::STORE_WATCH`] until one of the events, or `done` once the edge
    /// stopped by itself.
    pub(super) fn wait(&mut self, done: &CancellationToken, mut on_wake: impl FnMut(Wake)) {
        lgwks_runtime::rt::runtime::block_on(async move {
            let mut looks = lgwks_runtime::rt::time::interval(watch::STORE_WATCH);
            loop {
                lgwks_runtime::rt::select! {
                    stopped = self.stops.recv() => {
                        self.ending = stopped == Stopped::Ending;
                        return;
                    }
                    _ = looks.tick() => on_wake(Wake::Look),
                    () = done.cancelled() => return,
                }
            }
        });
    }

    /// Waits for the drain, `done`, and answers whether the totals are due before it: when the
    /// console, the session or the system ends, be it the stop itself or an event after a Ctrl-C or
    /// Ctrl-Break, and the requests under way outlast [`ENDING_GRACE`].
    pub(super) fn cut_short(&mut self, done: &CancellationToken) -> bool {
        let Self {
            ref mut stops,
            ending,
        } = *self;
        lgwks_runtime::rt::runtime::block_on(outlasts(done, ENDING_GRACE, async {
            if !ending {
                stops.ending().await;
            }
        }))
    }
}

/// Whether `done` is still to come `grace` after `ending`. It waits for as long as neither comes.
#[cfg(any(windows, test))]
async fn outlasts(
    done: &CancellationToken,
    grace: Duration,
    ending: impl Future<Output = ()>,
) -> bool {
    lgwks_runtime::rt::select! {
        () = done.cancelled() => return false,
        () = ending => {}
    }
    timeout(grace, done.cancelled()).await.is_err()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lgwks_runtime::rt::runtime::block_on;

    use super::{CancellationToken, outlasts};

    /// The grace starts at the event that ends the process, however long the drain ran before it. A
    /// drain with no such event is waited for until it ends, and one that ended is never cut short.
    #[test]
    fn a_drain_is_cut_short_only_by_an_ending_and_only_past_its_grace() {
        let (short, long) = (Duration::from_millis(1), Duration::from_secs(3_600));
        let done = CancellationToken::new();
        let heard = CancellationToken::new();
        let late = std::thread::scope(|scope| {
            let drain = scope.spawn(|| block_on(outlasts(&done, short, heard.cancelled())));
            assert!(!drain.is_finished(), "no event has come");
            heard.cancel();
            drain.join()
        });
        assert!(
            matches!(late, Ok(true)),
            "an event during the drain: {late:?}"
        );
        assert!(!block_on(outlasts(&done, long, async { done.cancel() })));
        assert!(!block_on(outlasts(&done, short, std::future::pending())));
    }
}
