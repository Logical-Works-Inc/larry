//! larry#866: the recovery window. A journal the recovery keeps for a passing fault must not
//! hold a place in the next start's window ahead of a journal never tried, and the kept ones
//! take turns, so no dead run's reservation waits forever to settle as `OutcomeUnknown`.
//!
//! The oracle is the fault each file was given and the count of starts, never the code's own
//! ordering.

use std::collections::BTreeSet;
use std::path::PathBuf;

use super::super::journal_path;
use super::super::{Recovery, Swept, sweep_window};
use super::keyed::{HOST, evidence, recover};
use super::{SEEDS, TestResult, scratch_directory, settings};
use crate::executor::ledger::Ledger;
use crate::faults::Faults;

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
            evidence(&state, &fresh)?.is_some_and(|line| line.contains("recovered")),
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

/// larry#502: a sweep that keeps one journal still settles the next. A path no task names and a
/// journal whose bytes the store refuses are each kept, and a sound journal after them is still set
/// aside as recovered evidence; a sweep that broke at the first kept journal instead of going on
/// would leave the sound one a running journal forever. Source: CWE-400 (an unbounded sweep).
#[cfg(unix)]
#[test]
fn sim_a_kept_journal_does_not_stop_the_sweep_from_settling_the_next() -> TestResult {
    let (scopes, capacity) = settings()?;
    let state = scratch_directory()?;
    let faults = Faults::operator(Some(&state));
    let ledger = Ledger::open(&state)?;
    for id in ["a-real-journal", "a-sound-journal"] {
        drop(HOST.open(&journal_path(&state, id), capacity)?);
    }
    // A link to a real journal recovers, but its bytes are a file the store refuses to copy.
    let real = journal_path(&state, "a-real-journal");
    let linked = journal_path(&state, "a-linked-journal");
    std::os::unix::fs::symlink(&real, &linked)?;
    let sound = journal_path(&state, "a-sound-journal");
    let mut recovery = Recovery::default();
    // A path with no file stem is a journal no task names; it is kept, never settled.
    sweep_window(
        &mut recovery,
        &ledger,
        &state,
        &faults,
        vec![PathBuf::from("/"), linked.clone(), sound.clone()],
        Swept {
            policy: &scopes,
            key: &HOST,
            claimed: false,
        },
    )?;
    assert!(
        linked.exists(),
        "a journal whose bytes are refused stays for the next start"
    );
    assert!(
        !sound.exists(),
        "the sweep went on past the kept journals to settle the sound one"
    );
    assert!(
        evidence(&state, "a-sound-journal")?.is_some(),
        "the sound journal is set aside as recovered evidence"
    );
    Ok(())
}
