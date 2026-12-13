//! Seeded reports through `larry junit check` (larry#945, ADR 0265): one seed draws a whole nextest
//! report, tests of several binaries, each passing or ending one of the ways nextest marks a test
//! that did not pass, and the verdict must equal what the report holds; the same seed then cuts the
//! report, miscounts it and repeats a test, and none of the three may pass.
//!
//! Source: nextest's JUnit report (<https://nexte.st/docs/machine-readable/junit/>), CWE-754 (a cut
//! or empty report read as a pass) and CWE-345 (a report that counts wrong trusted as written).
//! Requirement proved: the `simulation` and `e2e/journey` checks pass exactly when the one test
//! run's report holds a test of their set and every such test passed, for hundreds of drawn
//! reports; same seed, same verdict and same bytes.

use crate::junit_journey::{BINARY, Spec, ending, passing, report, report_declaring};
use crate::temp_dir;

use std::error::Error;
use std::ffi::OsString;
use std::fs;

use lgwks_larry::junit::run;
use lgwks_std::seeded::Seeded;
use temp_dir::TempDir;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Seeds drawn.
const SEEDS: u64 = 400;

/// What a test ends with when it passed.
const PASSED: &str = "";

/// What a test ends with when it did not pass, one way each.
const FAILED: [&str; 5] = [
    "<failure message=\"m\" type=\"t\">o</failure>",
    "<error message=\"m\" type=\"t\">o</error>",
    "<skipped/>",
    "<flakyFailure message=\"m\" type=\"t\">o</flakyFailure>",
    "<rerunFailure message=\"m\" type=\"t\">o</rerunFailure>",
];

/// The classes and name prefixes a test is drawn from; only the first pair is the set.
const KINDS: [(&str, &str); 4] = [
    (BINARY, "sim_"),
    (BINARY, "e2e_journey::"),
    ("lgwks_larry", "sim_"),
    ("lgwks_larry::bin/larry", "sim_"),
];

/// One drawn test.
struct Drawn {
    /// Whether it belongs to the set the check judges.
    in_set: bool,
    /// Its `classname`.
    class: &'static str,
    /// Its elements.
    inside: &'static str,
    /// Its name.
    name: String,
}

/// Runs the check on `text` for the set `sim_` of the one binary: the verdict (`None` when the
/// check refused) and what it printed.
fn judge(dir: &TempDir, text: &str) -> Result<(Option<bool>, String), Box<dyn Error>> {
    let file = dir.path().join("junit.xml");
    fs::write(&file, text)?;
    let args = [
        OsString::from("check"),
        file.into_os_string(),
        OsString::from("simulation"),
        OsString::from(BINARY),
        OsString::from("sim_"),
    ];
    let mut said = Vec::new();
    let verdict = match run(&args, &mut said) {
        Ok(passed) => Some(passed),
        Err(refusal) => {
            said.extend_from_slice(refusal.to_string().as_bytes());
            None
        }
    };
    Ok((verdict, String::from_utf8(said)?))
}

/// The report of `drawn`, declaring `declared` tests.
fn text_of(declared: usize, drawn: &[Drawn]) -> Result<String, Box<dyn Error>> {
    let specs: Vec<Spec<'_>> = drawn
        .iter()
        .map(|test| Spec {
            class: test.class,
            name: &test.name,
            inside: test.inside,
        })
        .collect();
    report_declaring(declared, &specs)
}

/// Draws the tests of one seed.
fn draw(seed: u64, rng: &mut Seeded) -> Result<Vec<Drawn>, Box<dyn Error>> {
    let mut drawn = Vec::new();
    for index in 0..rng.index(40)? {
        let which = rng.index(KINDS.len())?;
        let &(class, prefix) = KINDS.get(which).ok_or("a kind")?;
        let inside = if rng.index(8)? == 0 {
            *FAILED.get(rng.index(FAILED.len())?).ok_or("an ending")?
        } else {
            PASSED
        };
        drawn.push(Drawn {
            in_set: which == 0,
            class,
            inside,
            name: format!("{prefix}m{seed}::t{index}"),
        });
    }
    Ok(drawn)
}

#[test]
fn sim_a_drawn_report_is_judged_as_it_is_written_and_no_fault_of_it_passes() -> TestResult {
    let dir = TempDir::new()?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let drawn = draw(seed, &mut rng)?;
        let set = drawn.iter().filter(|test| test.in_set).count();
        let failing = drawn
            .iter()
            .filter(|test| test.in_set && test.inside != PASSED)
            .count();

        let whole = text_of(drawn.len(), &drawn)?;
        let (verdict, said) = judge(&dir, &whole)?;
        let expected = (set > 0).then_some(failing == 0);
        assert_eq!(
            verdict, expected,
            "seed {seed}: {set} in the set, {failing} not passing: {said}"
        );
        if set > 0 {
            assert!(
                said.contains(&format!("{failing} of {set} tests in the set did not pass")),
                "seed {seed}: the verdict counts the set: {said}"
            );
            assert_eq!(
                said.matches("did not pass: ").count(),
                failing.min(20),
                "seed {seed}: each failing test is named: {said}"
            );
        }
        let (again, said_again) = judge(&dir, &whole)?;
        assert_eq!(
            (again, said_again),
            (verdict, said),
            "seed {seed}: the same report, the same verdict"
        );

        let at = rng.index(whole.trim_end().len())?;
        let (cut, _) = judge(&dir, whole.get(..at).ok_or("a cut")?)?;
        assert_ne!(
            cut,
            Some(true),
            "seed {seed}: the report cut at byte {at} passes"
        );

        let (miscounted, _) = judge(&dir, &text_of(drawn.len().saturating_add(1), &drawn)?)?;
        assert_eq!(
            miscounted, None,
            "seed {seed}: one test too many is declared"
        );

        if let Some(first) = drawn.first() {
            let twice = [passing(&first.name), passing(&first.name)];
            let (repeated, _) = judge(&dir, &report(&twice)?)?;
            assert_eq!(
                repeated, None,
                "seed {seed}: a test listed twice is refused"
            );
            let lone = [ending(&first.name, FAILED[0])];
            let (failed, _) = judge(&dir, &report(&lone)?)?;
            assert_eq!(
                failed,
                first.name.starts_with("sim_").then_some(false),
                "seed {seed}: one failing test"
            );
        }
    }
    Ok(())
}
