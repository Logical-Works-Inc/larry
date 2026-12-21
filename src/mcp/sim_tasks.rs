//! Seeded simulations of the runs a server holds and the one writer (larry#506).
//!
//! Source: MCP 2025-11-25 and 2026-07-28 (Cancellation, Progress) and CWE-400
//! (uncontrolled resource consumption). One seed drives every admit, cancel,
//! progress and finish against a reference model, on the shipped registry.

use std::collections::BTreeMap;
use std::error::Error;
use std::io::{self, Write};

use lgwks_runtime::rt::sync::CancellationToken;
use lgwks_std::json::{self, Value, json};

use super::super::wire;
use super::{Admission, Era, MAX_HELD, Outbox};
use crate::faults::Faults;

#[path = "../../tests/support/rng.rs"]
mod rng;
use rng::Rng;

/// The same bound and order through the real reader and runners.
#[path = "sim_reader.rs"]
mod reader;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Seeds the registry simulation runs, each twice.
const SEEDS: u64 = 2_000;
/// Steps of one seed.
const STEPS: u32 = 200;
/// Distinct request ids: more than the bound, so it is reached.
const IDS: u32 = 30;

/// A held run of the reference model.
struct Model {
    /// The token the registry issued.
    token: CancellationToken,
    /// Whether the model cancelled it.
    cancelled: bool,
    /// The era its request opened in.
    era: Era,
}

/// One seed's run: the lines written, checked against the lines the reference
/// model owes, and how often the bound refused.
fn replay(seed: u64) -> io::Result<(Vec<u8>, u32)> {
    let mut rng = Rng(seed);
    let mut written = Vec::new();
    let mut owed = Vec::new();
    let mut full = 0_u32;
    let faults = Faults::operator(None);
    {
        let outbox = Outbox::new(&mut written, Faults::operator(None));
        let mut held: BTreeMap<u32, Model> = BTreeMap::new();
        for step in 0..STEPS {
            let id = rng.below(IDS);
            let key = Value::from(id);
            match rng.below(10) {
                0..=4 => match outbox.admit(&key) {
                    Admission::Held(token) => {
                        assert!(
                            !held.contains_key(&id) && held.len() < MAX_HELD,
                            "seed {seed} step {step}: admitted past the model"
                        );
                        let era = match rng.below(2) {
                            0 => Era::Initialized,
                            _ => Era::Stateless,
                        };
                        let model = Model {
                            token,
                            cancelled: false,
                            era,
                        };
                        held.insert(id, model);
                    }
                    Admission::Reused => {
                        assert!(held.contains_key(&id), "seed {seed} step {step}: not held");
                    }
                    Admission::Full => {
                        assert_eq!(held.len(), MAX_HELD, "seed {seed} step {step}: not full");
                        full = full.saturating_add(1);
                    }
                },
                5 => {
                    outbox.cancel(&key);
                    if let Some(model) = held.get_mut(&id) {
                        model.cancelled = true;
                    }
                }
                6 => {
                    if let Some(model) = held.get(&id) {
                        let note = wire::notification("notifications/progress", json!(step));
                        outbox.progress(&model.token, &note);
                        if !model.cancelled {
                            owed.extend(wire::encode(&note, &faults));
                        }
                    }
                }
                _ => {
                    if let Some(model) = held.remove(&id) {
                        let reply = wire::result(&key, json!(step));
                        outbox.finish(&key, model.era, &model.token, &reply);
                        if !(model.era == Era::Stateless && model.cancelled) {
                            owed.extend(wire::encode(&reply, &faults));
                        }
                    }
                }
            }
            for model in held.values() {
                assert_eq!(
                    model.token.is_cancelled(),
                    model.cancelled,
                    "seed {seed} step {step}: a cancel reached the wrong run"
                );
            }
        }
        outbox.cancel_all();
        assert!(
            held.values().all(|model| model.token.is_cancelled()),
            "seed {seed}: end of input cancels every held run"
        );
        outbox.close()?;
    }
    assert_eq!(written, owed, "seed {seed}: exactly the owed lines");
    Ok((written, full))
}

/// Ids are unique among held runs, the bound is exact, a cancel reaches only
/// its run, nothing follows a stateless cancel, and one seed writes one trace.
#[test]
fn sim_the_registry_matches_the_reference_for_every_seed() -> TestResult {
    let mut refused = 0_u32;
    for seed in 0..SEEDS {
        let (first, full) = replay(seed)?;
        let (second, _) = replay(seed)?;
        assert_eq!(first, second, "seed {seed}: one seed, one trace");
        refused = refused.saturating_add(full);
    }
    assert!(refused > 0, "the sweep reaches the bound");
    Ok(())
}

/// The writer encodes with its server's channel of secondary faults, and a sound
/// reply goes out as one line with nothing reported on it (larry#515, ADR 0169).
#[test]
fn a_sound_reply_is_one_line_and_reports_no_secondary_fault() -> TestResult {
    let (faults, seen) = crate::faults::tests::collected(None);
    let mut written = Vec::new();
    {
        let outbox = Outbox::new(&mut written, faults);
        outbox.send(&wire::result(&json!(1), json!({})));
        outbox.close()?;
    }
    assert_eq!(written.iter().filter(|byte| **byte == b'\n').count(), 1);
    assert_eq!(seen.faults()?, [], "a sound reply reports nothing");
    Ok(())
}

/// A writer that takes `left` lines and then fails.
struct Failing<'a> {
    /// Lines it still takes.
    left: u32,
    /// Writes attempted.
    tried: &'a mut u32,
}

impl Write for Failing<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        *self.tried = self.tried.saturating_add(1);
        match self.left.checked_sub(1) {
            Some(left) => {
                self.left = left;
                Ok(bytes.len())
            }
            None => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The first write fault cancels every held run, nothing more is written, and
/// the server ends with that fault.
#[test]
fn sim_a_write_fault_cancels_every_run_and_writes_nothing_more() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Rng(seed);
        let takes = rng.below(8);
        let runs = rng.index(20)?.saturating_add(1);
        let mut tried = 0_u32;
        let writer = Failing {
            left: takes,
            tried: &mut tried,
        };
        let outbox = Outbox::new(writer, Faults::operator(None));
        let mut tokens = Vec::new();
        for id in 0..runs {
            if let Admission::Held(token) = outbox.admit(&Value::from(id)) {
                tokens.push(token);
            }
        }
        for line in 0..takes {
            outbox.send(&json!(line));
            assert!(!outbox.broken(), "seed {seed}: line {line} was taken");
        }
        assert!(
            !tokens.iter().any(CancellationToken::is_cancelled),
            "seed {seed}: nothing is cancelled while writes land"
        );
        outbox.send(&json!("lost"));
        outbox.send(&json!("never tried"));
        assert!(outbox.broken(), "seed {seed}: the fault is kept");
        assert!(
            tokens.iter().all(CancellationToken::is_cancelled),
            "seed {seed}: every run is cancelled"
        );
        let ended = outbox.close().map_err(|fault| fault.kind());
        assert_eq!(ended, Err(io::ErrorKind::BrokenPipe), "seed {seed}");
        assert_eq!(
            tried,
            takes.saturating_add(1),
            "seed {seed}: one write past the last, then none"
        );
    }
    Ok(())
}

/// Runners finishing at once never tear a line: every line is one whole reply
/// and every held run is answered once.
#[test]
fn sim_concurrent_runners_never_tear_a_line() -> TestResult {
    for seed in 0..64_u64 {
        let mut written = Vec::new();
        {
            let outbox = Outbox::new(&mut written, Faults::operator(None));
            let mut runs = Vec::new();
            for id in 0..MAX_HELD {
                let key = json!(format!("{seed}-{id}"));
                if let Admission::Held(token) = outbox.admit(&key) {
                    runs.push((key, token));
                }
            }
            std::thread::scope(|threads| {
                for run in &runs {
                    let outbox = &outbox;
                    threads.spawn(move || {
                        let (ref key, ref token) = *run;
                        for step in 0..4_u32 {
                            let note = wire::notification("notifications/progress", json!(step));
                            outbox.progress(token, &note);
                        }
                        let reply = wire::result(key, json!("x".repeat(4_096)));
                        outbox.finish(key, Era::Initialized, token, &reply);
                    });
                }
            });
            outbox.close()?;
        }
        let mut answered = 0_usize;
        for line in String::from_utf8(written)?.lines() {
            let frame: Value = json::from_str(line)?;
            if frame.get("id").is_some() {
                answered = answered.saturating_add(1);
            }
        }
        assert_eq!(answered, MAX_HELD, "seed {seed}: one reply each");
    }
    Ok(())
}
