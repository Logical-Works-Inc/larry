//! larry#515: the secondary faults and edge errors of the executor, each one typed event on
//! its state directory's channel beside the primary outcome (ADR 0169).
//!
//! Requirement proved: a refused record of a failed run, a kept sweep entry and a kept journal
//! are each told once with their state directory, and a clock before the epoch is a clock
//! fault, never an expired lease. Source: OWASP ASVS 4.0.3 section 7.4 (errors are handled and
//! logged), and POSIX time(2), whose epoch a platform clock may read before.

use std::error::Error;
use std::time::{Duration, SystemTime};

use larry_runtime::error::RuntimeError;
use lgwks_std::seeded::Seeded;

use super::ExecError;
use super::gate::{self, Subject, admit_and_run, lease_end};
use super::prepared::prepare;
use super::receipt::Seal;
use super::recovery::{JOURNALS_DIR, journal_path};
use super::sim_tree::{Shape, origin, scratch, settings};
use crate::faults::Fault;
use crate::faults::tests::collected;

/// What every simulation here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The journal capacities swept: one of them has room for the body to run and none for the
/// record after it.
const CAPACITIES: std::ops::RangeInclusive<usize> = 1..=16;

/// A failed body whose record the journal then refuses keeps its own failure, and the refused
/// record is one event.
#[test]
fn sim_a_failed_body_whose_record_is_refused_reports_the_record() -> TestResult {
    let (state, root) = (scratch("secondary-state")?, scratch("secondary-root")?);
    let settings = settings(&state, None)?;
    let made = origin(&settings, &root, 8, Shape::Git)?;
    let prepared = prepare(&settings)?;
    let mut refused_records = 0_usize;
    for capacity in CAPACITIES {
        let (channel, seen) = collected(Some(settings.state_dir()));
        let mut bounded = settings.clone();
        bounded.faults = channel;
        bounded.journal_capacity = Some(capacity);
        let mut ran = false;
        let outcome = admit_and_run(
            Subject {
                required: gate::isolated_scopes(),
                path: &made.dir,
                bytes: b"document",
            },
            &bounded,
            &format!("record-{capacity}"),
            "digest",
            prepared.tenant,
            Seal {
                id: prepared.seal_id,
                key: &prepared.seal_key,
            },
            || {
                ran = true;
                Err(ExecError::PathUnset)
            },
        );
        let events = seen.faults()?;
        if !ran {
            assert!(
                events.is_empty(),
                "capacity {capacity}: nothing ran, so nothing is secondary: {events:?}"
            );
            continue;
        }
        assert!(
            matches!(outcome, Err(ExecError::PathUnset)),
            "capacity {capacity}: the body's own failure is the answer: {outcome:?}"
        );
        match *events.as_slice() {
            [] => {}
            [Fault::RecordUnsealed { ref refused }] => {
                assert!(!refused.is_empty(), "capacity {capacity}: the cause");
                refused_records = refused_records.saturating_add(1);
            }
            ref other => return Err(format!("capacity {capacity}: {other:?}").into()),
        }
    }
    assert!(
        refused_records > 0,
        "some capacity ran the body and refused its record"
    );
    Ok(())
}

/// A clock reading before the epoch refuses the lease as a clock fault; at the epoch and after
/// it the lease is placed exactly.
#[test]
fn sim_a_clock_before_the_epoch_refuses_the_lease_as_a_clock_fault() -> TestResult {
    let lease = Duration::from_secs(30);
    for seed in 0..64 {
        let mut stream = Seeded::from_seed(seed);
        let offset = Duration::new(
            stream.below(1 << 31)?,
            u32::try_from(stream.below(1_000_000_000)?)?.saturating_add(1),
        );
        let before = SystemTime::UNIX_EPOCH
            .checked_sub(offset)
            .ok_or("an instant before the epoch")?;
        assert!(
            matches!(
                lease_end(before, lease),
                Err(RuntimeError::ClockBeforeEpoch(_))
            ),
            "seed {seed}: {offset:?} before the epoch"
        );
        let after = SystemTime::UNIX_EPOCH
            .checked_add(offset)
            .ok_or("an instant after the epoch")?;
        assert_eq!(
            lease_end(after, lease)?,
            after.checked_add(lease).ok_or("a lease end")?,
            "seed {seed}: after the epoch the lease is placed"
        );
    }
    assert_eq!(
        lease_end(SystemTime::UNIX_EPOCH, lease)?,
        SystemTime::UNIX_EPOCH
            .checked_add(lease)
            .ok_or("a lease end")?,
        "the epoch itself is not before it"
    );
    Ok(())
}

/// A start-up that keeps a workspace and a journal it cannot settle tells each once, on the
/// channel of its state directory: a directory at a run's lock path refuses both, even to root.
#[test]
fn sim_each_kept_entry_of_a_start_is_one_event() -> TestResult {
    for seed in 0..4 {
        let state = scratch("secondary-kept")?;
        let mut settings = settings(&state, None)?;
        let (channel, seen) = collected(Some(settings.state_dir()));
        settings.faults = channel;
        let runs = Seeded::from_seed(seed).below(3)?.saturating_add(1);
        let state_dir = settings.state_dir().to_path_buf();
        std::fs::create_dir_all(state_dir.join(JOURNALS_DIR))?;
        let mut expected = Vec::new();
        for number in 0..runs {
            let id = format!("stuck-{number}");
            let journal = journal_path(&state_dir, &id);
            let workspace = state_dir.join("ws").join(&id);
            std::fs::create_dir_all(&workspace)?;
            std::fs::write(&journal, b"evidence")?;
            std::fs::create_dir(journal.with_extension("lock"))?;
            expected.push(("sweep", workspace));
            expected.push(("recovery", journal));
        }
        prepare(&settings)?;
        let mut told = Vec::new();
        for event in seen.events()? {
            assert_eq!(
                event.state.as_deref(),
                Some(state_dir.as_path()),
                "seed {seed}: the state directory is named"
            );
            told.push(match event.fault {
                Fault::SweepKept { entry, .. } => ("sweep", entry),
                Fault::RecoveryKept { entry, .. } => ("recovery", entry),
                other => return Err(format!("seed {seed}: {other:?}").into()),
            });
        }
        told.sort();
        expected.sort();
        assert_eq!(told, expected, "seed {seed}: one event per kept entry");
    }
    Ok(())
}
