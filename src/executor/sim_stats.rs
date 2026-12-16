//! The two measurements the performance tests and the paint-latency test read (`crate::stats`),
//! which lost every test of their own when `larry eval` left (larry#903): a nearest-rank
//! percentile and Linux's high-water resident set. A percentile that rounds one rank wrong turns
//! every p99 the suite prints into another number, and a resident set that parses wrong turns the
//! memory bound into a pass. The oracle for the percentile is its definition, counted, not its
//! rank formula.

use std::error::Error;

use lgwks_std::seeded::Seeded;

use crate::stats::{peak_rss_kib, percentile};

/// What every simulation here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Seeds the percentile family draws from.
const SEEDS: u64 = 64;

/// The smallest sample that at least `percent` percent of `sorted` do not exceed, counted one
/// sample at a time: the definition, with no rank arithmetic.
fn covering(sorted: &[u64], percent: usize) -> Option<u64> {
    sorted.iter().copied().find(|candidate| {
        let at_most = sorted
            .iter()
            .filter(|sample| **sample <= *candidate)
            .count();
        at_most.saturating_mul(100) >= percent.saturating_mul(sorted.len())
    })
}

/// A paste of a hundred timings, ties and all, asks for p0, p50, p95, p99, p100 and the p101 a
/// fat finger types: every answer is the sample the definition names, the answers never fall as
/// the percent rises, nothing past p100 or in no samples is an answer, and a percent that wraps
/// the multiplication is no answer either. Bug caught: a rank off by one, or a ceiling taken as
/// a floor, moves the p99 of every latency this suite prints.
#[test]
fn sim_percentile_is_the_smallest_sample_that_covers_the_percent() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(0x9903_0000 ^ seed);
        let len = usize::try_from(rng.below(300)?)?.saturating_add(1);
        let spread = rng.below(40)?.saturating_add(1);
        let mut samples = Vec::with_capacity(len);
        for _ in 0..len {
            samples.push(rng.below(spread)?);
        }
        samples.sort_unstable();
        let mut last = None;
        for percent in 0..=100_usize {
            let got = percentile(&samples, percent);
            assert_eq!(
                got,
                covering(&samples, percent),
                "seed {seed}: p{percent} of {len} samples spread over {spread}"
            );
            assert!(
                got >= last,
                "seed {seed}: p{percent} fell below the percent before it"
            );
            last = got;
        }
        assert_eq!(
            percentile(&samples, 100),
            samples.last().copied(),
            "seed {seed}: p100 is the largest"
        );
        assert_eq!(
            percentile(&samples, 0),
            samples.first().copied(),
            "seed {seed}: p0 is the smallest"
        );
        for past in [101, 1_000, usize::MAX.wrapping_shr(7), usize::MAX] {
            assert_eq!(
                percentile(&samples, past),
                None,
                "seed {seed}: p{past} covers more than all"
            );
        }
        assert_eq!(
            percentile(&[], usize::try_from(seed)?),
            None,
            "seed {seed}: no samples, no answer"
        );
    }
    Ok(())
}

/// A run that holds 48 MiB it has touched has a high-water mark of at least that on Linux, which
/// never falls, and no mark anywhere else. Bug caught: a parser that reads the wrong field, the
/// wrong unit or the first digit of the number leaves the memory bound of every performance test
/// asserting against a number that is not the process's.
#[test]
fn the_high_water_mark_follows_what_the_process_holds() -> TestResult {
    let before = peak_rss_kib();
    let held: Vec<u8> = vec![1_u8; 48 * 1024 * 1024];
    let held = std::hint::black_box(held);
    let after = peak_rss_kib();
    if cfg!(target_os = "linux") {
        let (Some(before), Some(after)) = (before, after) else {
            return Err("Linux reports a high-water mark".into());
        };
        assert!(
            after >= before,
            "the mark fell from {before} to {after} KiB"
        );
        assert!(
            after >= 48 * 1024,
            "{after} KiB is less than the 48 MiB this process holds"
        );
    } else {
        assert_eq!((before, after), (None, None), "no other target reports one");
    }
    assert_eq!(held.len(), 48 * 1024 * 1024);
    Ok(())
}
