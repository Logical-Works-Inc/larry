//! The measured cost of a session's patch path (larry#640, SD-5): printed on the
//! build box before and after the change. A measurement, not a simulation.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::Instant;

use crate::executor::Ledger;
use crate::executor::patch::{Patch, Undo, apply_patch};
use crate::executor::sim_tree::scratch;
use crate::stats::percentile;

/// What the measurement returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Samples each timed patch runs.
const SAMPLES: usize = 64;

/// A patch that updates `files` files of about 4 KiB, and the text of each
/// before it.
fn wide(files: usize) -> (BTreeMap<String, String>, Patch) {
    let mut before = BTreeMap::new();
    let mut sections = Vec::new();
    let mut expect_digests = BTreeMap::new();
    let filler = "filler line of text\n".repeat(200);
    for file in 0..files {
        let path = format!("f{file}.txt");
        let text = format!("head {file}\n{filler}");
        sections.push(format!(
            "*** Update File: {path}\n@@\n-head {file}\n+HEAD {file}\n"
        ));
        let digest = lgwks_std::hash::blake3(text.as_bytes()).to_hex();
        expect_digests.insert(path.clone(), digest);
        before.insert(path, text);
    }
    let text = format!("*** Begin Patch\n{}*** End Patch\n", sections.concat());
    let sent = Patch {
        text,
        expect_digests,
    };
    (before, sent)
}

/// This process's peak resident set line, `None` where the host has no
/// `/proc/self/status`.
fn peak_rss() -> Result<Option<String>, std::io::Error> {
    let status = match std::fs::read_to_string("/proc/self/status") {
        Ok(status) => status,
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(cause) => return Err(cause),
    };
    Ok(status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:").map(|kib| kib.trim().to_owned())))
}

/// The p50, p95, p99 and worst time of the patch path for 2 and 16 files.
#[test]
fn a_patch_prints_its_latency_and_peak_rss() -> TestResult {
    for files in [2, 16] {
        let root = scratch("patch-latency")?;
        let state = scratch("patch-latency-state")?;
        let ledger = Ledger::open(&state)?;
        let log = Undo {
            ledger: &ledger,
            task_id: "patch-latency",
        };
        let (before, sent) = wide(files);
        let mut taken = Vec::new();
        for _ in 0..SAMPLES {
            for (path, text) in &before {
                std::fs::write(root.join(path), text)?;
            }
            let began = Instant::now();
            apply_patch(&root, &sent, &log)?;
            taken.push(u64::try_from(began.elapsed().as_micros())?);
        }
        taken.sort_unstable();
        let mut report = std::io::stderr().lock();
        writeln!(
            report,
            "patch of {files} files, {SAMPLES} samples: p50 {:?} us, p95 {:?} us, p99 {:?} us, max {:?} us, peak RSS {:?}",
            percentile(&taken, 50),
            percentile(&taken, 95),
            percentile(&taken, 99),
            taken.last(),
            peak_rss()?
        )?;
    }
    Ok(())
}
