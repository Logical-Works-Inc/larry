//! larry#515: the secondary faults and edge errors of the executor, each one typed event on
//! its state directory's channel beside the primary outcome (ADR 0169).
//!
//! Requirement proved: a refused record of a failed run, a kept sweep entry and a kept journal
//! are each told once with their state directory, and a clock before the epoch is a clock
//! fault, never an expired lease. Source: OWASP ASVS 4.0.3 section 7.4 (errors are handled and
//! logged), and POSIX time(2), whose epoch a platform clock may read before.

use std::error::Error;
use std::time::{Duration, SystemTime};

use crate::runtime::error::RuntimeError;
use lgwks_std::json::Value;
use lgwks_std::seeded::{DrawError, Seeded};

use super::gate::lease_end;
#[cfg(unix)]
use super::gate::{self, Subject, admit_and_run};
#[cfg(unix)]
use super::prepared::prepare;
#[cfg(unix)]
use super::receipt::Seal;
#[cfg(unix)]
use super::recovery::{JOURNALS_DIR, journal_path};
#[cfg(unix)]
use super::sim_tree::{Shape, origin, scratch, settings};
#[cfg(unix)]
use super::{ExecError, Task, execute, identity};
#[cfg(unix)]
use crate::faults::tests::collected;
use crate::faults::{Event, Fault, Faults};
#[cfg(unix)]
use crate::stats::percentile;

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
fn every_fault(entry: &str, refused: &str, stranded: u64) -> Vec<Told> {
    let at = || std::path::PathBuf::from(entry);
    let why = || refused.to_owned();
    let held = || ("entry", Value::from(entry));
    let cause = || ("refused", Value::from(refused));
    Vec::from([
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
            Fault::RecoveryKept {
                entry: at(),
                refused: why(),
            },
            "recovery",
            "kept",
            vec![held(), cause()],
        ),
        #[cfg(unix)]
        (
            Fault::LinkKept { entry: at() },
            "workspace",
            "link",
            vec![held()],
        ),
        (
            Fault::Withheld {
                entry: at(),
                entries: 2,
            },
            "workspace",
            "withheld",
            vec![held(), ("entries", Value::from(2))],
        ),
        (
            Fault::ReplyUnencodable { refused: why() },
            "mcp",
            "reply_unencodable",
            vec![cause()],
        ),
    ])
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
#[cfg(unix)]
const CAPACITIES: std::ops::RangeInclusive<usize> = 1..=16;

/// A failed body whose record the journal then refuses keeps its own failure, and the refused
/// record is one event.
#[cfg(unix)]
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
#[cfg(unix)]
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
            told.push(if let Fault::SweepKept { entry, .. } = event.fault {
                ("sweep", entry)
            } else if let Fault::RecoveryKept { entry, .. } = event.fault {
                ("recovery", entry)
            } else {
                return Err(format!("seed {seed}: {:?}", event.fault).into());
            });
        }
        told.sort();
        expected.sort();
        assert_eq!(told, expected, "seed {seed}: one event per kept entry");
    }
    Ok(())
}

/// A host sweeps and recovers once (larry#500): a start refused in its sweep leaves the host to
/// try again, the first one that finishes tells each stuck entry, later starts read none of them
/// again, and a journal a sibling leaves while the host lives is recovered by the next host. The
/// count of stuck runs is drawn from the seed.
#[cfg(unix)]
#[test]
fn sim_a_host_recovers_leftovers_once_and_later_starts_read_none() -> TestResult {
    for seed in 0..4 {
        let state = scratch("secondary-once")?;
        let mut first_host = settings(&state, None)?;
        let (channel, seen) = collected(Some(first_host.state_dir()));
        first_host.faults = channel;
        let runs = Seeded::from_seed(seed).below(3)?.saturating_add(1);
        let state_dir = first_host.state_dir().to_path_buf();
        std::fs::create_dir_all(state_dir.join(JOURNALS_DIR))?;
        let listed = state_dir.join("ws");
        std::fs::write(&listed, b"no directory")?;
        assert!(
            matches!(prepare(&first_host), Err(ExecError::Workspace(_))),
            "seed {seed}: a sweep that cannot list refuses the start"
        );
        std::fs::remove_file(&listed)?;
        for number in 0..runs {
            let journal = journal_path(&state_dir, &format!("stuck-{number}"));
            std::fs::create_dir_all(state_dir.join("ws").join(format!("stuck-{number}")))?;
            std::fs::write(&journal, b"evidence")?;
            std::fs::create_dir(journal.with_extension("lock"))?;
        }
        prepare(&first_host)?;
        let told = seen.events()?.len();
        assert!(told > 0, "seed {seed}: the first start tells what it kept");
        let sibling = journal_path(&state_dir, "sibling");
        std::fs::write(&sibling, b"evidence")?;
        let shared = first_host.clone();
        prepare(&first_host)?;
        prepare(&shared)?;
        assert_eq!(
            seen.events()?.len(),
            told,
            "seed {seed}: a later start reads no leftover"
        );
        assert!(sibling.exists(), "seed {seed}: it waits for the next host");
        prepare(&settings(&state, None)?)?;
        assert!(!sibling.exists(), "seed {seed}: the next host recovers it");
    }
    Ok(())
}

/// A keyed retry on a host that already started still answers from the journal a dead sibling
/// left for its run: it settles that one journal under the run's lock and runs nothing
/// (larry#500, larry#834).
#[cfg(unix)]
#[test]
fn sim_a_keyed_retry_on_a_running_host_answers_from_a_sibling_journal() -> TestResult {
    let (state, root) = (
        scratch("secondary-keyed")?,
        scratch("secondary-keyed-root")?,
    );
    let host = settings(&state, None)?;
    let made = origin(&host, &root, 2, Shape::Git)?;
    let prepared = prepare(&host)?;
    let text = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["true"]],"idempotency_key":"once"}}"#,
        made.dir.display()
    );
    let task = Task::parse(text.as_bytes())?;
    let id = identity::run_id(&task, &prepared.tenant, |_| Ok(false))?;
    std::fs::create_dir_all(host.state_dir().join(JOURNALS_DIR))?;
    std::fs::write(journal_path(host.state_dir(), &id), b"evidence")?;
    let report = execute(&task, &host)?.json().clone();
    let denied = report.get("denied").map(Value::to_string);
    assert!(
        denied.is_some_and(|lines| lines.contains("set aside") || lines.contains("recovered")),
        "{report}"
    );
    Ok(())
}

/// Prints what a task start costs on one host with no leftover and with 1,024 journals it keeps:
/// the first start, then p50, p95 and p99 of 64 later ones, and the peak RSS where the host
/// reports one (larry#500). No time is asserted; the count of events proves what was read.
#[cfg(unix)]
#[test]
fn a_start_with_leftovers_prints_its_percentiles() -> TestResult {
    use std::io::Write as _;
    for leftovers in [0, 1024] {
        let state = scratch("secondary-cost")?;
        let mut host = settings(&state, None)?;
        let (channel, seen) = collected(Some(host.state_dir()));
        host.faults = channel;
        std::fs::create_dir_all(host.state_dir().join(JOURNALS_DIR))?;
        for number in 0..leftovers {
            let journal = journal_path(host.state_dir(), &format!("stuck-{number}"));
            std::fs::write(&journal, b"evidence")?;
            std::fs::create_dir(journal.with_extension("lock"))?;
        }
        let clock = crate::runtime::live_clock()?;
        let timed = || -> Result<u64, Box<dyn Error>> {
            let before = clock.now();
            prepare(&host)?;
            Ok(u64::try_from(
                clock.now().saturating_sub(before).as_micros(),
            )?)
        };
        let first = timed()?;
        let mut later = Vec::new();
        for _ in 0..64 {
            later.push(timed()?);
        }
        later.sort_unstable();
        let at = |percent| percentile(&later, percent);
        let mut out = std::io::stdout().lock();
        writeln!(
            out,
            "leftovers {leftovers}: first {first} us, later p50 {:?} p95 {:?} p99 {:?} us",
            at(50),
            at(95),
            at(99)
        )?;
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            let peak = status.lines().find(|line| line.starts_with("VmHWM"));
            writeln!(out, "{peak:?}")?;
        }
        assert_eq!(
            seen.events()?.len(),
            leftovers,
            "each kept journal is told once"
        );
    }
    Ok(())
}

/// The percentile and the resident set the performance tests read (larry#903).
#[path = "sim_stats.rs"]
mod stats_sim;
