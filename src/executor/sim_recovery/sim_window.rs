//! larry#866: the recovery window. A journal the recovery keeps for a passing fault must not
//! hold a place in the next start's window ahead of a journal never tried, and the kept ones
//! take turns, so no dead run's reservation waits forever to settle as `OutcomeUnknown`.
//!
//! The oracle is the fault each file was given and the count of starts, never the code's own
//! ordering.

use std::collections::BTreeSet;
use std::path::PathBuf;

use super::super::{journal_path, recovered_evidence};
use super::keyed::{HOST, recover};
use super::{SEEDS, TestResult, scratch_directory, settings};

/// One past the most journals one start recovers.
const KEPT: usize = 1025;

/// 1,025 journals the device refuses to open, named to sort before one fresh journal: the next
/// start recovers the fresh one, any two starts in a row try every kept one, and once the fault
/// clears two starts set all of them aside.
#[cfg(unix)]
#[test]
fn sim_kept_journals_never_starve_a_fresh_one_past_the_window() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let (scopes, capacity) = settings()?;
    for seed in SEEDS {
        let state = scratch_directory()?;
        let faulted: Vec<PathBuf> = (0..KEPT)
            .map(|index| journal_path(&state, &format!("k-{seed:x}-{index:04}")))
            .collect();
        for path in &faulted {
            std::fs::write(path, b"")?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000))?;
        }
        let fresh = format!("z-fresh-{seed:x}");
        drop(HOST.open(&journal_path(&state, &fresh), capacity)?);

        let first = recover(&state, &scopes)?;
        assert_eq!(first.kept.len(), 1024, "seed {seed}: the window is 1024");
        let second = recover(&state, &scopes)?;
        assert!(
            recovered_evidence(&state, &fresh)?.is_some_and(|line| line.contains("recovered")),
            "seed {seed}: the fresh journal is recovered at the next start"
        );
        assert_eq!(second.set_aside, 1, "seed {seed}: only the fresh one");
        let third = recover(&state, &scopes)?;
        let tried: BTreeSet<PathBuf> = second
            .kept
            .iter()
            .chain(&third.kept)
            .map(|kept| kept.path.clone())
            .collect();
        assert_eq!(
            tried.len(),
            KEPT,
            "seed {seed}: two starts try every kept one"
        );

        for path in &faulted {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        let fourth = recover(&state, &scopes)?;
        let fifth = recover(&state, &scopes)?;
        assert_eq!(
            fourth.set_aside.saturating_add(fifth.set_aside),
            KEPT,
            "seed {seed}: every cleared journal is set aside"
        );
        assert!(fifth.kept.is_empty(), "seed {seed}: nothing is kept");
    }
    Ok(())
}
