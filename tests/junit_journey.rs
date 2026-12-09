//! `larry junit check` on the shipped binary (larry#945, ADR 0265): the `simulation` and
//! `e2e/journey` checks pass from the one test run's report, so the report must never pass what
//! the run did not prove.
//!
//! Source: nextest's JUnit report (<https://nexte.st/docs/machine-readable/junit/>: `classname`
//! is the binary id, `name` the test path, and a `failure`, `error`, `skipped`, `flakyFailure` or
//! `rerunFailure` child marks a test that did not pass); CWE-400 (a report past its bound),
//! CWE-59 (a report that is a link) and CWE-754 (a cut or empty report read as a pass).
//! Requirement proved: a set passes only when it holds a test and every test of it passed; each
//! malformed, cut, repeated, miscounted, foreign, linked, unreadable or oversized report is a
//! refusal that exits 1, and no cut of a valid report passes.

use crate::exec_cli::make_fifo;
use crate::larry_cli;
use crate::temp_dir;

use std::error::Error;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Output;

use larry_cli::{spawn_larry_args, stderr_of};
use temp_dir::TempDir;

/// What every journey returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The binary id nextest gives the one integration binary.
pub(crate) const BINARY: &str = "lgwks_larry::it";

/// One test of a fixture report.
pub(crate) struct Spec<'src> {
    /// Its `classname`.
    pub(crate) class: &'src str,
    /// Its `name`.
    pub(crate) name: &'src str,
    /// The elements inside it, as the report writes them.
    pub(crate) inside: &'src str,
}

/// A test of the one binary that passed.
pub(crate) fn passing(name: &str) -> Spec<'_> {
    Spec {
        class: BINARY,
        name,
        inside: "",
    }
}

/// A test of the one binary that ends with `inside`.
pub(crate) fn ending<'src>(name: &'src str, inside: &'src str) -> Spec<'src> {
    Spec {
        class: BINARY,
        name,
        inside,
    }
}

/// A report as nextest writes it, declaring `declared` tests.
pub(crate) fn report_declaring(
    declared: usize,
    specs: &[Spec<'_>],
) -> Result<String, Box<dyn Error>> {
    let mut text = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    writeln!(
        text,
        "<testsuites name=\"nextest-run\" tests=\"{declared}\" failures=\"0\" errors=\"0\" uuid=\"0\" timestamp=\"2026-12-08T00:00:00Z\" time=\"1.0\">"
    )?;
    writeln!(
        text,
        "    <testsuite name=\"{BINARY}\" tests=\"{declared}\" disabled=\"0\" errors=\"0\" failures=\"0\">"
    )?;
    for spec in specs {
        if spec.inside.is_empty() {
            writeln!(
                text,
                "        <testcase name=\"{}\" classname=\"{}\" timestamp=\"2026-12-08T00:00:00Z\" time=\"0.1\"/>",
                spec.name, spec.class
            )?;
        } else {
            writeln!(
                text,
                "        <testcase name=\"{}\" classname=\"{}\" timestamp=\"2026-12-08T00:00:00Z\" time=\"0.1\">\n            {}\n        </testcase>",
                spec.name, spec.class, spec.inside
            )?;
        }
    }
    text.push_str("    </testsuite>\n</testsuites>\n");
    Ok(text)
}

/// A report declaring exactly the tests it lists.
pub(crate) fn report(specs: &[Spec<'_>]) -> Result<String, Box<dyn Error>> {
    report_declaring(specs.len(), specs)
}

/// Runs `larry junit check` on the file `report` names, for the set of `prefix` in `class`.
fn check_set(report: &Path, class: &str, prefix: &str) -> Result<Output, Box<dyn Error>> {
    let path = report.to_str().ok_or("a report path that is text")?;
    Ok(spawn_larry_args(
        &["junit", "check", path, "simulation", class, prefix],
        &[],
        b"",
    )?
    .wait_with_output()?)
}

/// Writes `text` as a report in a fresh directory and checks the set `sim_` of the binary.
fn check_text(text: &str) -> Result<(TempDir, Output), Box<dyn Error>> {
    let dir = TempDir::new()?;
    let file = dir.path().join("junit.xml");
    fs::write(&file, text)?;
    let output = check_set(&file, BINARY, "sim_")?;
    Ok((dir, output))
}

/// The check refused: it exits 1 and its stderr holds `reason`.
fn assert_refused(output: &Output, reason: &str) {
    assert_eq!(
        output.status.code(),
        Some(1),
        "a refusal exits 1: {}",
        stderr_of(output)
    );
    assert!(
        stderr_of(output).contains(reason) && stderr_of(output).contains("fail closed"),
        "the refusal names {reason:?} and says it failed closed: {}",
        stderr_of(output)
    );
}

#[test]
fn a_set_whose_every_test_passed_passes_beside_a_failure_outside_it() -> TestResult {
    let text = report(&[
        passing("sim_cancel::a"),
        passing("sim_cancel::b"),
        passing("sim_serve::c"),
        ending(
            "e2e_journey::d",
            "<failure message=\"boom\" type=\"test failure\">stack</failure>",
        ),
    ])?;
    let (_dir, output) = check_text(&text)?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "the set passed: {}",
        stderr_of(&output)
    );
    let said = String::from_utf8(output.stdout)?;
    assert!(
        said.contains(
            "simulation: passed: 0 of 3 tests in the set did not pass (4 tests in the report)"
        ),
        "the verdict counts the set, not the report: {said}"
    );
    Ok(())
}

#[test]
fn each_way_a_test_can_not_pass_fails_the_set_and_is_named() -> TestResult {
    let children = [
        "<failure message=\"m\" type=\"test failure\">out</failure>",
        "<error message=\"m\" type=\"test error\">out</error>",
        "<skipped/>",
        "<flakyFailure message=\"m\" type=\"test failure\">out</flakyFailure>",
        "<rerunFailure message=\"m\" type=\"test failure\">out</rerunFailure>",
    ];
    for child in children {
        let text = report(&[passing("sim_a::fine"), ending("sim_a::broken", child)])?;
        let (_dir, output) = check_text(&text)?;
        assert_eq!(
            output.status.code(),
            Some(2),
            "{child} fails the set with the rejected status: {}",
            stderr_of(&output)
        );
        let said = String::from_utf8(output.stdout)?;
        assert!(
            said.contains("simulation: FAILED: 1 of 2")
                && said.contains("simulation: did not pass: sim_a::broken"),
            "{child} is counted and named: {said}"
        );
    }
    Ok(())
}

#[test]
fn a_verdict_names_at_most_twenty_failures_and_counts_the_rest() -> TestResult {
    let names: Vec<String> = (0..25).map(|index| format!("sim_many::t{index}")).collect();
    let specs: Vec<Spec<'_>> = names
        .iter()
        .map(|name| ending(name, "<failure message=\"m\" type=\"t\">o</failure>"))
        .collect();
    let (_dir, output) = check_text(&report(&specs)?)?;
    assert_eq!(output.status.code(), Some(2), "25 failures fail the set");
    let said = String::from_utf8(output.stdout)?;
    assert_eq!(
        said.matches("did not pass: sim_many::").count(),
        20,
        "the verdict names 20: {said}"
    );
    assert!(
        said.contains("simulation: and 5 more"),
        "the rest are counted: {said}"
    );
    Ok(())
}

#[test]
fn a_set_with_no_test_proves_nothing() -> TestResult {
    let text = report(&[passing("e2e_journey::only"), passing("other::x")])?;
    let (_dir, output) = check_text(&text)?;
    assert_refused(&output, "nothing was proven");
    Ok(())
}

#[test]
fn another_binary_with_the_same_prefix_is_not_the_set() -> TestResult {
    let foreign = Spec {
        class: "lgwks_larry",
        name: "sim_unit::x",
        inside: "",
    };
    let (_dir, output) = check_text(&report(&[foreign])?)?;
    assert_refused(&output, "nothing was proven");
    Ok(())
}

#[test]
fn names_are_read_through_their_character_references() -> TestResult {
    let text = report(&[
        passing("sim_a::q&amp;&#97;&#x62;"),
        ending("sim_a::bad", "<failure/>"),
    ])?;
    let (_dir, output) = check_text(&text)?;
    assert_eq!(
        output.status.code(),
        Some(2),
        "the failure still fails the set"
    );
    let ok = report(&[passing("sim_a::q&amp;&#97;&#x62;")])?;
    let (_dir, passed) = check_text(&ok)?;
    assert_eq!(passed.status.code(), Some(0), "{}", stderr_of(&passed));
    let unknown = report(&[passing("sim_a::&nbsp;")])?;
    let (_dir, refused) = check_text(&unknown)?;
    assert_refused(&refused, "character reference");
    Ok(())
}

#[test]
fn a_report_that_is_not_the_shape_nextest_writes_is_refused() -> TestResult {
    let cases: [(String, &str); 7] = [
        (
            report_declaring(2, &[passing("sim_a::x")])?,
            "declares 2 tests and lists 1",
        ),
        (
            report(&[passing("sim_a::x"), passing("sim_a::x")])?,
            "lists one test twice",
        ),
        (
            report(&[ending("sim_a::x", "<note>hi</note>")])?,
            "an element where nextest writes none",
        ),
        (
            report(&[passing("sim_a::x")])?.replace("</testsuites>", "</testsuite>"),
            "closes an element out of order",
        ),
        (
            format!(
                "<!DOCTYPE x [<!ENTITY a \"b\">]>\n{}",
                report(&[passing("sim_a::x")])?
            ),
            "DTD",
        ),
        (
            report(&[passing("sim_a::x")])?.replace("classname=", "class="),
            "without its",
        ),
        (String::from("not xml at all"), "no <testsuites> root"),
    ];
    for (text, reason) in cases {
        let (_dir, output) = check_text(&text)?;
        assert_refused(&output, reason);
    }
    Ok(())
}

#[test]
fn no_cut_of_a_valid_report_passes() -> TestResult {
    let text = report(&[
        passing("sim_a::x"),
        ending("sim_a::y", "<system-out><![CDATA[a < b > c]]></system-out>"),
        passing("sim_b::z"),
    ])?;
    let whole = text.trim_end();
    let dir = TempDir::new()?;
    let file = dir.path().join("junit.xml");
    for end in 0..whole.len() {
        let Some(cut) = whole.get(..end) else {
            continue;
        };
        fs::write(&file, cut)?;
        let args: Vec<OsString> = [
            "check",
            file.to_str().ok_or("path text")?,
            "simulation",
            BINARY,
            "sim_",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let mut out = Vec::new();
        let verdict = lgwks_larry::junit::run(&args, &mut out);
        assert!(
            !matches!(verdict, Ok(true)),
            "the report cut at byte {end} must not pass: {cut:?}"
        );
    }
    fs::write(&file, whole)?;
    let output = check_set(&file, BINARY, "sim_")?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "the whole report passes: {}",
        stderr_of(&output)
    );
    Ok(())
}

#[test]
fn a_report_that_is_missing_a_link_a_fifo_or_too_large_is_refused() -> TestResult {
    let dir = TempDir::new()?;
    let missing = dir.path().join("absent.xml");
    assert_refused(&check_set(&missing, BINARY, "sim_")?, "is missing");

    let real = dir.path().join("real.xml");
    fs::write(&real, report(&[passing("sim_a::x")])?)?;
    let link = dir.path().join("link.xml");
    symlink(&real, &link)?;
    assert_refused(&check_set(&link, BINARY, "sim_")?, "symbolic link");

    let fifo = dir.path().join("fifo.xml");
    make_fifo(&fifo)?;
    assert_refused(&check_set(&fifo, BINARY, "sim_")?, "not a regular file");

    let huge = dir.path().join("huge.xml");
    File::create(&huge)?.set_len(67_108_865)?;
    assert_refused(&check_set(&huge, BINARY, "sim_")?, "past its byte bound");
    Ok(())
}

#[test]
fn a_wrong_command_line_is_refused_with_the_usage() -> TestResult {
    for args in [
        &["junit"][..],
        &["junit", "check"][..],
        &["junit", "judge", "a", "b", "c", "d"][..],
        &["junit", "check", "a", "b", "c", "d", "e"][..],
    ] {
        let output = spawn_larry_args(args, &[], b"")?.wait_with_output()?;
        assert_refused(&output, "usage: larry junit check");
    }
    Ok(())
}

#[test]
fn a_hundred_thousand_tests_are_judged_and_two_hundred_thousand_and_one_are_refused() -> TestResult
{
    let dir = TempDir::new()?;
    let file = dir.path().join("junit.xml");
    let names: Vec<String> = (0..100_000)
        .map(|index| format!("sim_big::t{index}"))
        .collect();
    let specs: Vec<Spec<'_>> = names.iter().map(|name| passing(name)).collect();
    fs::write(&file, report(&specs)?)?;
    let output = check_set(&file, BINARY, "sim_")?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "100,000 pass: {}",
        stderr_of(&output)
    );

    let more: Vec<String> = (0..200_001)
        .map(|index| format!("sim_big::t{index}"))
        .collect();
    let specs: Vec<Spec<'_>> = more.iter().map(|name| passing(name)).collect();
    fs::write(&file, report(&specs)?)?;
    let output = check_set(&file, BINARY, "sim_")?;
    assert_refused(&output, "more than 200000 tests");
    Ok(())
}
