//! What one paint of a full transcript costs (larry#523, ADR 0166): 512 entries of the largest
//! task a person can send. The percentiles and the peak are printed, never judged; what is
//! judged is the work, which is none for a repaint. Time is read on the estate clock.

use std::io::Write as _;
use std::num::TryFromIntError;

use lgwks_macros::Error;

use crate::executor::MAX_INSTRUCTION_BYTES;
use crate::stats::{peak_rss_kib, percentile};
use crate::tui::app::{App, MAX_ENTRIES};
use crate::tui::cells::{Entry, Header, wrap_count};

/// Paints timed.
const SAMPLES: usize = 40;

/// Why the measurement could not be taken.
#[derive(Debug, Error)]
enum MeasureError {
    /// The host clock reads before the epoch.
    #[error("clock: {0}")]
    Clock(#[from] crate::runtime::error::RuntimeError),
    /// A paint took longer than a u64 of microseconds holds.
    #[error("duration: {0}")]
    Duration(#[from] TryFromIntError),
    /// No paint was timed.
    #[error("no samples")]
    NoSamples,
    /// The figures could not be written.
    #[error("report: {0}")]
    Report(#[from] std::io::Error),
}

#[test]
fn draw_latency_with_full_transcript() -> Result<(), MeasureError> {
    let header = Header {
        version: String::from("0.0.0"),
        model: Ok(String::from("sim-model")),
        directory: String::from("work"),
        blocked: None,
    };
    let mut app = App::new(header, Vec::new(), 120, 34);
    let word = "boundary ";
    let words = MAX_INSTRUCTION_BYTES
        .checked_div(word.len())
        .into_iter()
        .sum();
    let largest = word.repeat(words);
    for _ in 0..MAX_ENTRIES {
        app.transcript().push(Entry::User(largest.clone()));
    }
    app.draw();
    wrap_count::take();
    let clock = crate::runtime::live_clock()?;
    let mut samples = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let started = clock.now();
        app.draw();
        let spent = clock.now().saturating_sub(started);
        samples.push(u64::try_from(spent.as_micros())?);
    }
    let work = wrap_count::take();
    samples.sort_unstable();
    let rank = |per_cent| percentile(&samples, per_cent).ok_or(MeasureError::NoSamples);
    let mut report = std::io::stderr().lock();
    writeln!(
        report,
        "full transcript draw: {SAMPLES} samples, p50 {} us, p95 {} us, p99 {} us, \
         {} rows wrapped by them, peak RSS {:?} KiB",
        rank(50)?,
        rank(95)?,
        rank(99)?,
        work.1,
        peak_rss_kib()
    )?;
    assert_eq!(work, (0, 0), "a repaint of a full transcript wraps nothing");
    Ok(())
}
