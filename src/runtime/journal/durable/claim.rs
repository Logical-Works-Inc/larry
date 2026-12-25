//! Which journal files this process holds, and which it closed a moment ago (larry#1057).
//!
//! The store's lock is a `flock`, which belongs to the open file description. A child another
//! thread forks holds a copy of every description until it execs, so a journal closed in that
//! window stays locked with no writer behind it. The store keeps its descriptor to itself, so
//! the close cannot unlock for the child too; an open tells that lock from a writer's instead.
//! It waits only for a file no handle here holds and this process closed under [`EXEC_WINDOW`]
//! ago: a child forked after the close has no copy. The kernel's lock alone still admits.
//!
//! Source: flock(2), "Locks created by flock() are associated with an open file description",
//! and fork(2), on the descriptors a child inherits.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A file by its volume and its number there, so every name of it is one file.
pub(super) type FileId = (u64, u128);

/// How long after a close a lock may still be a child's copy. An exec follows its fork in
/// milliseconds; past this the refusal stands.
const EXEC_WINDOW: Duration = Duration::from_secs(1);

/// The pause between two tries at a lock that may be a child's copy.
const RETRY: Duration = Duration::from_millis(1);

/// What this process did with one file.
#[derive(Debug, Default)]
struct Standing {
    /// Handles open on it. Two for a moment, when an open wins the lock before the handle that
    /// let it go has counted its close.
    live: usize,
    /// When the last of them closed.
    closed: Option<Instant>,
}

/// Every file held here or closed within [`EXEC_WINDOW`].
#[derive(Debug, Default)]
struct Claims(BTreeMap<FileId, Standing>);

impl Claims {
    /// Counts a handle on `file`, and forgets every file whose window has passed.
    fn take(&mut self, file: FileId, now: Instant) {
        self.0
            .retain(|_, standing| standing.live > 0 || standing.in_window(now));
        let standing = self.0.entry(file).or_default();
        standing.live = standing.live.saturating_add(1);
    }

    /// Counts the close of a handle on `file`.
    fn close(&mut self, file: FileId, now: Instant) {
        let standing = self.0.entry(file).or_default();
        standing.live = standing.live.saturating_sub(1);
        standing.closed = Some(now);
    }

    /// Whether a lock on `file` may be a copy in a child of this process: nobody here holds the
    /// file, and this process closed it within the window.
    fn may_be_a_copy(&self, file: FileId, now: Instant) -> bool {
        self.0
            .get(&file)
            .is_some_and(|standing| standing.live == 0 && standing.in_window(now))
    }
}

impl Standing {
    /// Whether the last close is under [`EXEC_WINDOW`] ago.
    fn in_window(&self, now: Instant) -> bool {
        self.closed
            .is_some_and(|closed| now.saturating_duration_since(closed) < EXEC_WINDOW)
    }
}

/// The claims of this process.
static CLAIMS: Mutex<Claims> = Mutex::new(Claims(BTreeMap::new()));

/// Rung when a handle opens, so a waiter on its file is refused at once.
static OPENED: Condvar = Condvar::new();

/// The claims, whatever a holder's panic left: every update leaves them whole.
fn claims() -> MutexGuard<'static, Claims> {
    CLAIMS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One open handle on a file. It is dropped after the store it stands for, so the window opens
/// once the store has let go of its descriptor.
#[derive(Debug)]
pub(super) struct Claim(Option<FileId>);

impl Claim {
    /// Counts the handle just opened on `file`; `None` where the platform names no file.
    pub(super) fn take(file: Option<FileId>) -> Self {
        if let Some(file) = file {
            claims().take(file, Instant::now());
            OPENED.notify_all();
        }
        Self(file)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(file) = self.0 {
            claims().close(file, Instant::now());
        }
    }
}

/// Pauses and answers `true` when a refused lock on `file` may be a copy in a child of this
/// process, so the open is worth another try; `false`, at once, when it is a writer's.
pub(super) fn outwait(file: Option<FileId>) -> bool {
    let held = claims();
    let copy = file.is_some_and(|file| held.may_be_a_copy(file, Instant::now()));
    if copy {
        drop(
            OPENED
                .wait_timeout(held, RETRY)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
    copy
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use lgwks_std::seeded::Seeded;

    use super::{Claim, Claims, EXEC_WINDOW, FileId, outwait};

    /// Fallible test outcome.
    type Outcome = Result<(), Box<dyn std::error::Error>>;

    /// Over any order of opens, closes and waits, only a file with no handle here and a close
    /// under the window ago is waited for, and nothing else is remembered past an open.
    #[test]
    fn sim_only_a_file_closed_here_a_moment_ago_is_waited_for() -> Outcome {
        let window = u64::try_from(EXEC_WINDOW.as_millis())?;
        let start = Instant::now();
        for seed in 0_u64..64 {
            let mut draw = Seeded::from_seed(seed);
            let mut claims = Claims::default();
            // What each file's handles did: how many are open, and when one last closed.
            let mut said: Vec<(FileId, usize, Option<u64>)> =
                (0_u128..4).map(|inode| ((seed, inode), 0, None)).collect();
            let mut at = 0_u64;
            for step in 0..256 {
                at = at.saturating_add(draw.below(window.checked_div(3).ok_or("a window")?)?);
                let now = start
                    .checked_add(Duration::from_millis(at))
                    .ok_or("an instant past the clock")?;
                let recent = |closed: Option<u64>| {
                    closed.is_some_and(|closed| at.saturating_sub(closed) < window)
                };
                let turn = usize::try_from(draw.below(4)?)?;
                let opens = draw.below(2)? == 0;
                let &mut (file, ref mut live, ref mut closed) =
                    said.get_mut(turn).ok_or("one of the files")?;
                if opens {
                    claims.take(file, now);
                    *live = live.saturating_add(1);
                    let kept = said
                        .iter()
                        .filter(|&&(_, live, closed)| live > 0 || recent(closed))
                        .count();
                    assert_eq!(claims.0.len(), kept, "seed {seed} step {step}");
                } else if *live > 0 {
                    claims.close(file, now);
                    *live = live.saturating_sub(1);
                    *closed = Some(at);
                }
                for &(file, live, closed) in &said {
                    assert_eq!(
                        claims.may_be_a_copy(file, now),
                        live == 0 && recent(closed),
                        "seed {seed} step {step} {file:?}"
                    );
                }
            }
        }
        Ok(())
    }

    /// The process's own claims: a file never held here and one held now are refused at once,
    /// and a close opens the window.
    #[test]
    fn a_dropped_claim_opens_the_window_and_a_live_one_closes_it() {
        // No device has this number, so no other test of the process names the file.
        let file = Some((u64::MAX, 1057));
        assert!(!outwait(None), "a file with no name here is a writer's");
        assert!(!outwait(file), "a file this process never held");
        let first = Claim::take(file);
        assert!(!outwait(file), "a file this process holds");
        drop(first);
        assert!(outwait(file), "a file this process just closed");
        let second = Claim::take(file);
        assert!(!outwait(file), "and holds again");
        drop(second);
    }
}
