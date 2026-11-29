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
use lgwks_std::json::Value;
use lgwks_std::seeded::{DrawError, Seeded};

use super::ExecError;
use super::gate::{self, Subject, admit_and_run, lease_end};
use super::prepared::prepare;
use super::receipt::Seal;
use super::recovery::{JOURNALS_DIR, journal_path};
use super::sim_tree::{Shape, origin, scratch, settings};
use crate::faults::tests::collected;
use crate::faults::{Event, Fault, Faults};

/// What every simulation here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// What a refusal or a path may hold: line breaks, quoting, terminal escapes and text that is
/// not ASCII, none of which may end or forge an operator line.
const HOSTILE: [char; 10] = [
    '\n', '\r', '"', '\\', '{', '\u{1b}', '\u{2028}', 'é', '/', 'a',
];

/// A seeded text of at most thirty-one hostile characters.
fn hostile(stream: &mut Seeded) -> Result<String, DrawError> {
    let mut text = String::new();
    for _ in 0..stream.below(32)? {
        if let Some(&next) = HOSTILE.get(stream.index(HOSTILE.len())?) {
            text.push(next);
        }
    }
    Ok(text)
}

/// A fault, the one member of its line that names it with the name, and the members it
/// carries beside its state directory.
type Told = (
    Fault,
    &'static str,
    &'static str,
    Vec<(&'static str, Value)>,
);

/// Every fault holding `entry`, `refused` and `stranded`.
fn every_fault(entry: &str, refused: &str, stranded: u64) -> [Told; 10] {
    let at = || std::path::PathBuf::from(entry);
    let why = || refused.to_owned();
    let held = || ("entry", Value::from(entry));
    let cause = || ("refused", Value::from(refused));
    [
        (
            Fault::LockKept { refused: why() },
            "run",
            "lock_kept",
            vec![cause()],
        ),
        (
            Fault::JournalKept {
                entry: at(),
                refused: why(),
            },
            "run",
            "journal_kept",
            vec![held(), cause()],
        ),
        (
            Fault::RecordUnsealed { refused: why() },
            "run",
            "record_unsealed",
            vec![cause()],
        ),
        (Fault::TreeGone, "session", "tree_gone", Vec::new()),
        (
            Fault::Stranded {
                entry: at(),
                refused: why(),
                stranded,
            },
            "sweep",
            "stranded",
            vec![held(), cause(), ("stranded", Value::from(stranded))],
        ),
        (
            Fault::SweepKept {
                entry: at(),
                refused: why(),
            },
            "sweep",
            "kept",
            vec![held(), cause()],
        ),
        (
            Fault::OriginKept {
                entry: at(),
                refused: why(),
            },
            "sweep",
            "origin-kept",
            vec![held(), cause()],
        ),
        (
            Fault::RecoveryKept {
                entry: at(),
                refused: why(),
            },
            "recovery",
            "kept",
            vec![held(), cause()],
        ),
        (
            Fault::LinkKept { entry: at() },
            "workspace",
            "link",
            vec![held()],
        ),
        (
            Fault::ReplyUnencodable { refused: why() },
            "mcp",
            "reply_unencodable",
            vec![cause()],
        ),
    ]
}

/// larry#730: every fault, with hostile text in it, is exactly one line of the operator's
/// channel, a JSON object that names the fault, its state directory and its own members and
/// nothing else. A host that takes it leaves the channel untouched; one that cannot sends the
/// same line there.
#[test]
fn sim_every_fault_is_one_operator_line_that_names_it() -> TestResult {
    for seed in 0..64 {
        let mut stream = Seeded::from_seed(seed);
        let entry = format!("/ws/{}", hostile(&mut stream)?);
        let refused = hostile(&mut stream)?;
        let stranded = stream.below(1 << 32)?;
        let state = (stream.below(2)? == 1).then(|| format!("/state/{seed}"));
        let named = match state {
            Some(ref directory) => Value::from(directory.as_str()),
            None => Value::Null,
        };
        let channel = Faults::operator(state.as_deref().map(std::path::Path::new));
        let full = channel.hosted_by(|_: &Event| false);
        let taking = channel.hosted_by(|_: &Event| true);
        for (fault, member, name, mut expected) in every_fault(&entry, &refused, stranded) {
            let mut taken = Vec::new();
            assert!(taking.emit_to(&mut taken, fault.clone()).is_none());
            assert!(taken.is_empty(), "seed {seed}: {name}: the host has it");

            let mut unclaimed = Vec::new();
            assert!(channel.emit_to(&mut unclaimed, fault.clone()).is_none());
            let mut sent_back = Vec::new();
            assert!(full.emit_to(&mut sent_back, fault).is_none());
            assert_eq!(unclaimed, sent_back, "seed {seed}: {name}: one line");

            let text = String::from_utf8(unclaimed)?;
            let line = text.strip_suffix('\n').ok_or("a line ends")?;
            assert!(
                !line.contains(['\n', '\r']),
                "seed {seed}: {name}: {line:?}"
            );
            let read: Value = lgwks_std::json::from_slice(line.as_bytes())?;
            expected.push((member, Value::from(name)));
            expected.push(("state", named.clone()));
            let object = read.as_object().ok_or("an object")?;
            assert_eq!(object.len(), expected.len(), "seed {seed}: {name}: {line}");
            for (key, value) in expected {
                assert_eq!(object.get(key), Some(&value), "seed {seed}: {name}: {key}");
            }
        }
    }
    Ok(())
}

/// larry#730: a channel's debug form is its state directory and whether a host holds it, never
/// its counts or the host, however many trees it has stranded.
#[test]
fn sim_a_channel_debugs_as_its_state_and_whether_a_host_holds_it() -> TestResult {
    for seed in 0..64 {
        let mut stream = Seeded::from_seed(seed);
        let drawn = hostile(&mut stream)?;
        let state = (stream.below(2)? == 1).then(|| std::path::PathBuf::from(drawn));
        let channel = Faults::operator(state.as_deref());
        let hosted = channel.hosted_by(|_: &Event| true);
        for _ in 0..stream.below(4)? {
            hosted.stranded(std::path::Path::new("/tree"), hostile(&mut stream)?);
        }
        for (faults, claimed) in [(&channel, false), (&hosted, true)] {
            assert_eq!(
                format!("{faults:?}"),
                format!("Faults {{ state: {state:?}, hosted: {claimed}, .. }}"),
                "seed {seed}"
            );
        }
    }
    Ok(())
}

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
