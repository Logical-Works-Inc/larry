//! The `larry run` shell host (larry#882, ADR 0241), driven by seeds: each ask is said as one
//! JSON line and answered by one stdin line, where only `y` or `yes` runs; end of input, a
//! long line and a broken stdout all decline. The oracle is the answer the seed draws.
//! Source: JSON Lines (one JSON value per line) and the "deny unless the person said yes"
//! permission flow of the Agent Client Protocol (ADR 0035).

#![cfg(test)]

use std::io::{self, Cursor, Write};

use lgwks_larry::embed::{Event, Host};
use lgwks_std::json::{self, Value};
use lgwks_std::seeded::Seeded;

use super::Shell;

/// What every simulation returns.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The answers a person may type, and whether each runs.
const ANSWERS: [(&str, bool); 8] = [
    ("y", true),
    ("yes", true),
    ("  y  ", true),
    ("n", false),
    ("no", false),
    ("Y", false),
    ("yess", false),
    ("", false),
];

/// A shell over `input` writing into a byte buffer.
fn shell(input: &str) -> Shell<Cursor<Vec<u8>>, Vec<u8>> {
    Shell {
        answers: Cursor::new(input.as_bytes().to_vec()),
        out: Vec::new(),
        broken: None,
    }
}

/// Each line `out` holds, parsed.
fn said(out: &[u8]) -> Result<Vec<Value>, json::Error> {
    String::from_utf8_lossy(out)
        .lines()
        .map(json::from_str::<Value>)
        .collect()
}

/// For every seed, a drawn run of asks is answered exactly as the drawn lines say, each ask
/// said before it is read, and an ask past the last line declines.
#[test]
fn sim_run_cli_each_ask_runs_only_on_its_yes_line() -> TestResult {
    for seed in 0..64_u64 {
        let mut rng = Seeded::from_seed(seed);
        let count = usize::try_from(rng.below(10)?)?.saturating_add(1);
        let mut drawn = Vec::new();
        for _ in 0..count {
            let pick = usize::try_from(rng.below(u64::try_from(ANSWERS.len())?)?)?;
            drawn.push(*ANSWERS.get(pick).ok_or("an answer")?);
        }
        let input: String = drawn.iter().map(|pair| format!("{}\n", pair.0)).collect();
        let mut host = shell(&input);
        for (step, pair) in drawn.iter().enumerate() {
            let got = if step % 2 == 0 {
                host.approve(step, "printf hi")
            } else {
                host.apply("+hi", &[String::from("hi.txt")])
            };
            assert_eq!(got, pair.1, "seed {seed} step {step} answer {:?}", pair.0);
        }
        assert!(
            !host.approve(count, "printf past"),
            "seed {seed}: end of input"
        );
        let lines = said(&host.out)?;
        assert_eq!(lines.len(), count.saturating_add(1), "seed {seed}");
        for (step, line) in lines.iter().enumerate() {
            let want = if step % 2 == 0 || step == count {
                "approve"
            } else {
                "apply"
            };
            assert_eq!(
                line.get("event").and_then(Value::as_str),
                Some(want),
                "seed {seed}"
            );
        }
    }
    Ok(())
}

/// A yes past the answer bound is not read as a yes: the line is cut at 64 bytes.
#[test]
fn a_long_answer_declines() {
    let mut host = shell(&format!("{}y\n", " ".repeat(80)));
    assert!(!host.approve(0, "printf hi"));
}

/// A stdout that refuses writes stops every ask: nothing is read and every ask declines, and
/// the first failure is kept for the exit.
#[test]
fn a_broken_stdout_declines_every_ask() {
    /// A writer that always fails.
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut host = Shell {
        answers: Cursor::new(b"y\ny\n".to_vec()),
        out: Closed,
        broken: None,
    };
    host.event(Event::Message("hi"));
    assert!(!host.approve(0, "printf hi"));
    assert!(!host.apply("+hi", &[]));
    assert!(host.broken.is_some());
    assert_eq!(host.answers.position(), 0, "nothing was read");
}

/// A stdin that fails to read declines the ask and keeps the failure for the exit.
#[test]
fn an_unreadable_stdin_declines_and_is_kept() {
    /// A reader that always fails.
    struct Broken;
    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::ConnectionReset))
        }
    }
    let mut host = Shell {
        answers: io::BufReader::new(Broken),
        out: Vec::new(),
        broken: None,
    };
    assert!(!host.approve(0, "printf hi"), "a failed read is no yes");
    assert!(host.broken.is_some(), "the failure is kept for the exit");
    assert!(!host.apply("+hi", &[]), "every later ask declines");
}

/// Every event is one JSON line naming it.
#[test]
fn each_event_is_one_named_line() -> TestResult {
    let mut host = shell("");
    host.event(Event::Started {
        step: 0,
        command: "ls",
    });
    host.event(Event::Finished {
        step: 0,
        observation: "exit 0",
        passed: true,
    });
    host.event(Event::Drafted("d"));
    host.event(Event::Message("m"));
    host.event(Event::Handed {
        line: "applied",
        applied: true,
    });
    let names: Vec<String> = said(&host.out)?
        .iter()
        .filter_map(|line| line.get("event").and_then(Value::as_str).map(String::from))
        .collect();
    assert_eq!(
        names,
        ["started", "finished", "drafted", "message", "handed"]
    );
    Ok(())
}
