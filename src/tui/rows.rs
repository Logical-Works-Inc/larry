//! The transcript's entries and the rows each was last wrapped into (larry#523, ADR 0165). A
//! paint wraps only what it has not wrapped at this width: it walks from the newest entry back
//! only as far as the rows it shows, and the rows kept off the screen are bounded.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;

use super::cells::Entry;
use super::style::Line;

/// Most wrapped rows kept once a paint ends, entries on screen aside. Past it the entries
/// farthest from the screen keep their row count alone and are wrapped again when they return.
pub(crate) const KEPT_ROWS: usize = 32_768;

/// What one entry was last wrapped into.
struct Laid {
    /// The width it was wrapped at.
    width: usize,
    /// How many rows that made.
    count: usize,
    /// Those rows, while they are kept.
    rows: Option<Vec<Line>>,
}

/// The entries, oldest first, each beside its last wrap. A cell is taken and set back, never
/// borrowed across a call, so a paint that only reads the transcript keeps what it wrapped. An
/// entry is never changed in place, so a wrap stays true until the width changes.
#[derive(Default)]
pub(crate) struct Log {
    /// The entries.
    entries: VecDeque<Entry>,
    /// One per entry, in the same order.
    laid: VecDeque<Cell<Option<Laid>>>,
}

impl From<VecDeque<Entry>> for Log {
    fn from(entries: VecDeque<Entry>) -> Self {
        let laid = entries.iter().map(|_| Cell::new(None)).collect();
        Self { entries, laid }
    }
}

/// A copy starts with nothing wrapped.
impl Clone for Log {
    fn clone(&self) -> Self {
        Self::from(self.entries.clone())
    }
}

impl fmt::Debug for Log {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Log")
            .field("entries", &self.entries)
            .finish_non_exhaustive()
    }
}

/// The wrap of `entry` at `width`: the one `slot` holds, else a new one.
fn lay(slot: &Cell<Option<Laid>>, entry: &Entry, width: usize) -> Laid {
    match slot.take() {
        Some(laid) if laid.width == width => laid,
        Some(_) | None => {
            let rows = entry.lines(width);
            Laid {
                width,
                count: rows.len(),
                rows: Some(rows),
            }
        }
    }
}

/// How many rows `slot` keeps.
fn kept_in(slot: &Cell<Option<Laid>>) -> usize {
    let laid = slot.take();
    let kept = match laid.as_ref().and_then(|laid| laid.rows.as_ref()) {
        Some(rows) => rows.len(),
        None => 0,
    };
    slot.set(laid);
    kept
}

/// Drops the rows `slot` keeps, its row count staying; returns how many went.
fn drop_rows(slot: &Cell<Option<Laid>>) -> usize {
    let dropped = kept_in(slot);
    let laid = slot.take();
    slot.set(laid.map(|laid| Laid { rows: None, ..laid }));
    dropped
}

impl Log {
    /// The entries, oldest first.
    pub(crate) const fn entries(&self) -> &VecDeque<Entry> {
        &self.entries
    }

    /// Adds `entry`, dropping the oldest once `bound` are held.
    pub(crate) fn push(&mut self, entry: Entry, bound: usize) {
        if self.entries.len() >= bound {
            self.entries.pop_front();
            self.laid.pop_front();
        }
        self.entries.push_back(entry);
        self.laid.push_back(Cell::new(None));
    }

    /// The entries from the newest back, each with its place and its slot.
    fn newest_first(&self) -> impl Iterator<Item = (usize, (&Entry, &Cell<Option<Laid>>))> {
        self.entries.iter().zip(&self.laid).enumerate().rev()
    }

    /// The rows from the bottom up, a blank one between entries, wrapped at `width` until
    /// `want` are counted or no entry is left.
    fn count(&self, width: usize, want: usize) -> usize {
        let mut have = 0_usize;
        for (index, (entry, slot)) in self.newest_first() {
            if have >= want {
                break;
            }
            let blank = usize::from(index.saturating_add(1) < self.entries.len());
            let laid = lay(slot, entry, width);
            have = have.saturating_add(blank).saturating_add(laid.count);
            slot.set(Some(laid));
        }
        have
    }

    /// `want`, or every row the transcript has at `width` when that is fewer.
    pub(crate) fn reach(&self, width: usize, want: usize) -> usize {
        self.count(width, want).min(want)
    }

    /// Hands `put` the `area` rows that stand `scroll` rows above the bottom at `width`, each
    /// with its row on the screen; a scroll past the top shows the first rows. The rows kept off
    /// the screen are bounded before it returns.
    pub(crate) fn window(
        &self,
        width: usize,
        scroll: usize,
        area: usize,
        mut put: impl FnMut(usize, &Line),
    ) {
        let have = self.count(width, scroll.saturating_add(area));
        let lift = scroll.min(have.saturating_sub(area));
        let top = lift.saturating_add(area).min(have);
        let (mut oldest, mut newest) = (self.entries.len(), 0);
        // Rows under the entry at hand: its last row stands `below` rows above the bottom.
        let mut below = 0_usize;
        for (index, (entry, slot)) in self.newest_first() {
            if below >= top {
                break;
            }
            let mut laid = lay(slot, entry, width);
            let above = below.saturating_add(laid.count);
            if above > lift {
                let rows = match laid.rows.take() {
                    Some(rows) => rows,
                    None => entry.lines(width),
                };
                // Row `at` of the entry stands `above - 1 - at` rows above the bottom.
                let shown = rows
                    .iter()
                    .enumerate()
                    .take(above.saturating_sub(lift))
                    .skip(above.saturating_sub(top));
                for (at, line) in shown {
                    put(top.saturating_add(at).saturating_sub(above), line);
                }
                laid.rows = Some(rows);
                oldest = oldest.min(index);
                newest = newest.max(index.saturating_add(1));
            }
            slot.set(Some(laid));
            below = above.saturating_add(1);
        }
        // A wrap at another width can never be painted again.
        for slot in &self.laid {
            slot.set(slot.take().filter(|laid| laid.width == width));
        }
        self.trim(oldest.min(newest)..newest);
    }

    /// Drops kept rows, farthest from the entries `shown` first, until at most [`KEPT_ROWS`]
    /// are kept or only the shown entries keep any.
    fn trim(&self, shown: Range<usize>) {
        let mut kept: usize = self.laid.iter().map(kept_in).sum();
        let (mut low, mut high) = (0_usize, self.laid.len());
        while kept > KEPT_ROWS {
            let older = shown.start.saturating_sub(low);
            let newer = high.saturating_sub(shown.end);
            let index = if older > 0 && older >= newer {
                low = low.saturating_add(1);
                low.saturating_sub(1)
            } else if newer > 0 {
                high = high.saturating_sub(1);
                high
            } else {
                return;
            };
            if let Some(slot) = self.laid.get(index) {
                kept = kept.saturating_sub(drop_rows(slot));
            }
        }
    }

    /// The rows kept now.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> usize {
        self.laid.iter().map(kept_in).sum()
    }
}
