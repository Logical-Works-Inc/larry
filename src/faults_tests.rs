//! The channel of secondary faults (larry#515, ADR 0169), and the collector the other
//! simulations claim a channel with.
//!
//! Requirement proved: an event names its state directory; an operator line that cannot be
//! written is counted and reported on the next one; each directory counts its own stranded
//! trees. Source: OWASP ASVS 4.0.3 section 7.3 (logging is not silently lost).

use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lgwks_std::json::Value;
use lgwks_std::seeded::Seeded;

use super::{Event, Fault, Faults, write_line};

/// Every event a claimed channel took, in order.
#[derive(Debug, Clone)]
pub(crate) struct Seen(Arc<Mutex<Vec<Event>>>);

impl Seen {
    /// The events taken so far.
    pub(crate) fn events(&self) -> Result<Vec<Event>, String> {
        self.0
            .lock()
            .map(|events| events.clone())
            .map_err(|poisoned| poisoned.to_string())
    }

    /// The faults taken so far.
    pub(crate) fn faults(&self) -> Result<Vec<Fault>, String> {
        Ok(self
            .events()?
            .into_iter()
            .map(|event| event.fault)
            .collect())
    }

    /// A sink that keeps every event it is offered.
    pub(crate) fn sink(&self) -> impl Fn(&Event) -> bool + Send + Sync + 'static {
        let kept = Arc::clone(&self.0);
        move |event| {
            kept.lock()
                .map(|mut events| events.push(event.clone()))
                .is_ok()
        }
    }

    /// An empty collector.
    pub(crate) fn new() -> Seen {
        Seen(Arc::new(Mutex::new(Vec::new())))
    }
}

/// A claimed channel of `state` and what it takes.
pub(crate) fn collected(state: Option<&Path>) -> (Faults, Seen) {
    let seen = Seen::new();
    (Faults::operator(state).hosted_by(seen.sink()), seen)
}

/// A writer that refuses its first `refusals` writes.
struct Refusing {
    /// Writes still to refuse.
    refusals: u64,
    /// What was written after them.
    written: Vec<u8>,
}

impl Write for Refusing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.refusals > 0 {
            self.refusals = self.refusals.saturating_sub(1);
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        self.written.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Seeded runs of refused operator writes: each refusal is answered with its cause, the first
/// line that goes out carries how many before it did not, and the next carries none.
#[test]
fn sim_a_lost_operator_line_is_counted_on_the_next_one() -> Result<(), Box<dyn Error>> {
    let event = Event {
        state: None,
        fault: Fault::TreeGone,
    };
    for seed in 0..64 {
        let refusals = Seeded::from_seed(seed).below(5)?;
        let lost = AtomicU64::new(0);
        let mut out = Refusing {
            refusals,
            written: Vec::new(),
        };
        for _ in 0..refusals {
            let refused = write_line(&mut out, &event, &lost);
            assert_eq!(
                refused.map(|cause| cause.kind()),
                Some(io::ErrorKind::StorageFull),
                "seed {seed}: the refusal is answered"
            );
        }
        assert_eq!(
            lost.load(Ordering::Acquire),
            refusals,
            "seed {seed}: every refused line is counted"
        );
        for _ in 0..2 {
            assert!(
                write_line(&mut out, &event, &lost).is_none(),
                "seed {seed}: a line that went out refuses nothing"
            );
        }
        let text = String::from_utf8(out.written)?;
        let mut lines = text.lines();
        let first: Value =
            lgwks_std::json::from_slice(lines.next().ok_or("the first line went out")?.as_bytes())?;
        let second: Value = lgwks_std::json::from_slice(
            lines.next().ok_or("the second line went out")?.as_bytes(),
        )?;
        assert_eq!(
            first.get("lost").and_then(Value::as_u64),
            (refusals > 0).then_some(refusals),
            "seed {seed}: the count goes out once"
        );
        assert!(second.get("lost").is_none(), "seed {seed}: and only once");
        assert_eq!(
            lost.load(Ordering::Acquire),
            0,
            "seed {seed}: nothing is owed"
        );
    }
    Ok(())
}

/// Each directory's channel counts its own stranded trees, and a claim of a channel shares
/// the count of the channel it claimed.
#[test]
fn sim_each_state_directory_counts_its_own_stranded_trees() -> Result<(), Box<dyn Error>> {
    for seed in 0..64 {
        let mut stream = Seeded::from_seed(seed);
        let (first, first_seen) = collected(Some(Path::new("/first")));
        let second = Faults::operator(Some(Path::new("/second")));
        let second_seen = Seen::new();
        let second = second.hosted_by(second_seen.sink());
        let claimed_again = first.hosted_by(first_seen.sink());
        let mut expected = [0_u64; 2];
        for _ in 0..stream.below(8)?.saturating_add(2) {
            let channel = stream.index(3)?;
            let (faults, directory) = match channel {
                0 => (&first, 0),
                1 => (&claimed_again, 0),
                _ => (&second, 1),
            };
            faults.stranded(Path::new("/tree"), String::from("held"));
            let count = expected.get_mut(directory).ok_or("two directories")?;
            *count = count.saturating_add(1);
        }
        for ((seen, state), expected) in [(&first_seen, "/first"), (&second_seen, "/second")]
            .into_iter()
            .zip(expected)
        {
            let counts: Vec<u64> = seen
                .events()?
                .iter()
                .map(|event| {
                    assert_eq!(event.state.as_deref(), Some(Path::new(state)));
                    event
                        .json()
                        .get("stranded")
                        .and_then(Value::as_u64)
                        .ok_or("a count")
                })
                .collect::<Result<_, _>>()?;
            assert_eq!(
                counts,
                (1..=expected).collect::<Vec<u64>>(),
                "seed {seed}: {state} counts only its own"
            );
        }
    }
    Ok(())
}

/// The operator's line names the state directory, or null when the process has none.
#[test]
fn an_event_names_its_state_directory() {
    let entry = || Path::new("/state/ws/run/link").to_path_buf();
    let faults = [
        (
            "sweep",
            "kept",
            Fault::SweepKept {
                entry: entry(),
                refused: String::from("held"),
            },
        ),
        // Only a Unix host resets the mode of a tree, so only it meets a link there.
        #[cfg(unix)]
        ("workspace", "link", Fault::LinkKept { entry: entry() }),
    ];
    for (kind, named_as, fault) in faults {
        let named = Event {
            state: Some(Path::new("/state").to_path_buf()),
            fault,
        }
        .json();
        assert_eq!(
            named.get("state").and_then(Value::as_str),
            Some("/state"),
            "{named}"
        );
        assert_eq!(
            named.get(kind).and_then(Value::as_str),
            Some(named_as),
            "{named}"
        );
        assert_eq!(
            named.get("entry").and_then(Value::as_str),
            Some("/state/ws/run/link"),
            "{named}"
        );
        let line = named.to_string();
        assert!(
            line.starts_with('{') && !line.contains('\n'),
            "one event is one JSON line: {line:?}"
        );
    }
    let unnamed = Event {
        state: None,
        fault: Fault::TreeGone,
    }
    .json();
    assert_eq!(unnamed.get("state"), Some(&Value::Null), "{unnamed}");
}
