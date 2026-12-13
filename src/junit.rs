//! `larry junit check`: whether every test of one named set passed in a nextest JUnit report
//! (larry#945, ADR 0265).
//!
//! The `test` job builds the suite once, runs it under `--profile ci` and uploads
//! `target/nextest/ci/junit.xml`. The `simulation` and `e2e/journey` checks are small jobs that
//! run this over that report instead of building and running the same tests again. A check passes
//! only when its set holds at least one test and every one of them passed; a report that is cut
//! short, links to nothing, repeats a test, counts wrong or holds an element nextest does not
//! write is a typed refusal, never a pass. Source: nextest's JUnit report
//! (<https://nexte.st/docs/machine-readable/junit/>), whose `classname` is the binary id and whose
//! `name` is the test path inside it; CWE-400 for the bounds.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Write};
use std::num::ParseIntError;
use std::path::Path;
use std::str::Utf8Error;

use lgwks_macros::Error;

use crate::governance::read::{ReadFault, read_bounded};

/// Bytes one report may hold: the whole suite's report is about a megabyte, with failures' output
/// a few more.
const MAX_REPORT_BYTES: u64 = 67_108_864;
/// Tests one report may list.
const MAX_CASES: usize = 200_000;
/// Failing tests the verdict names before it counts the rest.
const MAX_NAMED: usize = 20;
/// Elements one element may nest in; nextest's report nests three.
const MAX_DEPTH: usize = 4;

/// The attributes nextest always writes and this reader needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Needed {
    /// The root's count of tests.
    Tests,
    /// A test's binary id.
    Classname,
    /// A test's path inside its binary.
    Name,
}

impl Needed {
    /// The attribute's name in the report.
    const fn key(self) -> &'static str {
        match self {
            Self::Tests => "tests",
            Self::Classname => "classname",
            Self::Name => "name",
        }
    }
}

/// Why no verdict was given: each refusal fails the check closed.
#[derive(Debug, Error)]
enum Fault {
    /// The command line is not `check <report> <label> <binary> <prefix>`.
    #[error("usage: larry junit check <report.xml> <label> <binary id> <test name prefix>")]
    Usage,
    /// The report was refused before or while it was read.
    #[error("{0}")]
    Read(#[source] Refused),
    /// The report is not UTF-8 text.
    #[error("the report is not UTF-8 text: {0}")]
    Utf8(#[source] Utf8Error),
    /// A comment never ends.
    #[error("the report ends inside a comment")]
    UnterminatedComment,
    /// A CDATA section never ends.
    #[error("the report ends inside a CDATA section")]
    UnterminatedCdata,
    /// The XML declaration never ends.
    #[error("the report ends inside the XML declaration")]
    UnterminatedDeclaration,
    /// A tag never ends.
    #[error("the report ends inside a tag")]
    UnterminatedTag,
    /// A character reference never ends.
    #[error("the report ends inside a character reference")]
    UnterminatedReference,
    /// An element is still open at the end.
    #[error("the report ends inside an open element")]
    UnclosedElement,
    /// A DTD or another declaration: nextest writes none, and one can define entities.
    #[error("the report holds a DTD or another declaration, which nextest never writes")]
    Declaration,
    /// A tag with no name.
    #[error("the report holds a tag with no name")]
    NamelessTag,
    /// An attribute list that is not `name="value"` pairs, or a name written twice.
    #[error("the report holds an attribute list that is not unique name=\"value\" pairs")]
    Attributes,
    /// An attribute nextest always writes is missing.
    #[error("the report holds an element without its {0:?} attribute")]
    Missing(Needed),
    /// The root's test count is not a number.
    #[error("the declared test count is not a number: {0}")]
    Number(#[source] ParseIntError),
    /// A character reference this reader does not know.
    #[error("the report holds a character reference nextest never writes")]
    Entity,
    /// An element where nextest writes none.
    #[error("the report holds an element where nextest writes none")]
    Unexpected,
    /// A second root element.
    #[error("the report holds two root elements")]
    SecondRoot,
    /// No root element.
    #[error("the report holds no <testsuites> root")]
    NoRoot,
    /// Elements nested deeper than nextest nests them.
    #[error("the report nests elements deeper than nextest writes")]
    TooDeep,
    /// A closing tag that does not close the open element.
    #[error("the report closes an element out of order")]
    OutOfOrder,
    /// Two tests of one binary carry one name.
    #[error("the report lists one test twice")]
    Duplicate,
    /// More tests than a report may list.
    #[error("the report lists more than {limit} tests")]
    TooMany {
        /// The bound.
        limit: usize,
    },
    /// The report's own count is not the tests it lists.
    #[error("the report declares {declared} tests and lists {found}")]
    Count {
        /// The `tests` attribute of the root.
        declared: usize,
        /// The test elements read.
        found: usize,
    },
    /// The set holds no test: a check over nothing proves nothing.
    #[error("no test of the binary id starts with the prefix, so nothing was proven")]
    Empty,
    /// The verdict could not be written.
    #[error("the verdict cannot be written: {0}")]
    Output(#[source] io::Error),
}

/// Why `larry junit` gave no verdict. The check reads it as red (fail closed).
#[derive(Debug, Error)]
#[error("larry junit: {0} (fail closed)")]
pub struct JunitError(#[source] Fault);

/// One test of the report.
struct Case {
    /// The binary id: `classname`.
    class: String,
    /// The test path inside the binary: `name`.
    name: String,
    /// Whether it ended with no failure, error, retry or skip.
    passed: bool,
}

/// A tag of the document.
enum Tag<'src> {
    /// `<name attrs>` or `<name attrs/>`.
    Open {
        /// The element.
        name: &'src str,
        /// Everything after the name.
        attrs: &'src str,
        /// Whether it closes itself.
        empty: bool,
    },
    /// `</name>`.
    Close(&'src str),
}

/// What an element of the report is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `testsuites`, the one root.
    Root,
    /// `testsuite`, one per binary.
    Suite,
    /// `testcase`, one per test.
    Case,
    /// A child that says the test did not pass.
    Bad,
    /// A child that holds only output.
    Quiet,
}

/// The rest of the document, tag by tag.
struct Scanner<'src> {
    /// What no tag has consumed yet.
    text: &'src str,
}

/// The text after the first `end`, or `unterminated` when it never comes.
fn after<'src>(text: &'src str, end: &str, unterminated: Fault) -> Result<&'src str, Fault> {
    text.split_once(end)
        .map(|(_, rest)| rest)
        .ok_or(unterminated)
}

/// Splits `text` at the `>` that ends a tag, one inside a quoted value not counting.
fn split_tag(text: &str) -> Result<(&str, &str), Fault> {
    let mut quote: Option<char> = None;
    for (index, letter) in text.char_indices() {
        match (quote, letter) {
            (Some(open), found) if found == open => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(letter),
            (None, '>') => {
                let body = text.get(..index);
                let rest = text.get(index.saturating_add(1)..);
                return body.zip(rest).ok_or(Fault::UnterminatedTag);
            }
            (None, _) => {}
        }
    }
    Err(Fault::UnterminatedTag)
}

/// The tag a body between `<` and `>` is.
fn tag_of(body: &str) -> Result<Tag<'_>, Fault> {
    if let Some(name) = body.strip_prefix('/') {
        return Ok(Tag::Close(name.trim()));
    }
    let (inner, empty) = match body.strip_suffix('/') {
        Some(inner) => (inner, true),
        None => (body, false),
    };
    let (name, attrs) = match inner.split_once(char::is_whitespace) {
        Some(pair) => pair,
        None => (inner, ""),
    };
    if name.is_empty() {
        return Err(Fault::NamelessTag);
    }
    Ok(Tag::Open { name, attrs, empty })
}

impl<'src> Scanner<'src> {
    /// The next tag, or `None` at the end. Text between tags is never read; comments, CDATA and
    /// the XML declaration are skipped whole, and any other declaration is refused.
    fn next(&mut self) -> Result<Option<Tag<'src>>, Fault> {
        loop {
            let Some((_, tail)) = self.text.split_once('<') else {
                self.text = "";
                return Ok(None);
            };
            if let Some(rest) = tail.strip_prefix("!--") {
                self.text = after(rest, "-->", Fault::UnterminatedComment)?;
            } else if let Some(rest) = tail.strip_prefix("![CDATA[") {
                self.text = after(rest, "]]>", Fault::UnterminatedCdata)?;
            } else if let Some(rest) = tail.strip_prefix('?') {
                self.text = after(rest, "?>", Fault::UnterminatedDeclaration)?;
            } else if tail.starts_with('!') {
                return Err(Fault::Declaration);
            } else {
                let (body, rest) = split_tag(tail)?;
                self.text = rest;
                return tag_of(body).map(Some);
            }
        }
    }
}

/// `text` with its five named references and its numeric ones replaced.
fn unescape(text: &str) -> Result<String, Fault> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((head, tail)) = rest.split_once('&') {
        out.push_str(head);
        let (entity, tail) = tail.split_once(';').ok_or(Fault::UnterminatedReference)?;
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            other => {
                let digits = other.strip_prefix('#').ok_or(Fault::Entity)?;
                let code = match digits.strip_prefix('x') {
                    Some(hex) => u32::from_str_radix(hex, 16),
                    None => digits.parse(),
                };
                let letter = code.ok().and_then(char::from_u32).ok_or(Fault::Entity)?;
                out.push(letter);
            }
        }
        rest = tail;
    }
    out.push_str(rest);
    Ok(out)
}

/// The value of attribute `key` in `attrs`, or `None` when it is not there. A malformed list or a
/// key written twice is a refusal.
fn attribute(attrs: &str, key: &str) -> Result<Option<String>, Fault> {
    let mut found = None;
    let mut rest = attrs.trim();
    while !rest.is_empty() {
        let (name, tail) = rest.split_once('=').ok_or(Fault::Attributes)?;
        let tail = tail.trim_start();
        let quote = tail
            .chars()
            .next()
            .filter(|letter| matches!(letter, '"' | '\''))
            .ok_or(Fault::Attributes)?;
        let body = tail.get(1..).ok_or(Fault::Attributes)?;
        let (value, tail) = body.split_once(quote).ok_or(Fault::Attributes)?;
        if name.trim() == key {
            if found.is_some() {
                return Err(Fault::Attributes);
            }
            found = Some(unescape(value)?);
        }
        rest = tail.trim_start();
    }
    Ok(found)
}

/// The attribute `needed`, which nextest always writes.
fn required(attrs: &str, needed: Needed) -> Result<String, Fault> {
    attribute(attrs, needed.key())?.ok_or(Fault::Missing(needed))
}

/// What `name` is inside `parent`, or a refusal for an element nextest does not write there.
fn classify(parent: Option<&str>, name: &str) -> Result<Kind, Fault> {
    match (parent, name) {
        (None, "testsuites") => Ok(Kind::Root),
        (Some("testsuites"), "testsuite") => Ok(Kind::Suite),
        (Some("testsuite"), "testcase") => Ok(Kind::Case),
        (
            Some("testcase"),
            "failure" | "error" | "skipped" | "flakyFailure" | "flakyError" | "rerunFailure"
            | "rerunError",
        ) => Ok(Kind::Bad),
        (Some("testcase"), "system-out" | "system-err") => Ok(Kind::Quiet),
        _ => Err(Fault::Unexpected),
    }
}

/// Every test of a report, and the count its root declares.
struct Report {
    /// The root's `tests` attribute.
    declared: usize,
    /// The tests read.
    cases: Vec<Case>,
}

/// The tests read so far, each name once.
struct Cases {
    /// The tests, in report order.
    list: Vec<Case>,
    /// Each test's binary id and name.
    names: BTreeSet<(String, String)>,
}

impl Cases {
    /// Files the test just closed, refusing a name twice and a report past the bound.
    fn file(&mut self, case: Case) -> Result<(), Fault> {
        if self.list.len() >= MAX_CASES {
            return Err(Fault::TooMany { limit: MAX_CASES });
        }
        if !self.names.insert((case.class.clone(), case.name.clone())) {
            return Err(Fault::Duplicate);
        }
        self.list.push(case);
        Ok(())
    }
}

/// Reads one report.
fn parse(text: &str) -> Result<Report, Fault> {
    let mut scanner = Scanner { text };
    let mut stack: Vec<&str> = Vec::new();
    let mut declared: Option<usize> = None;
    let mut cases = Cases {
        list: Vec::new(),
        names: BTreeSet::new(),
    };
    let mut current: Option<Case> = None;
    while let Some(tag) = scanner.next()? {
        match tag {
            Tag::Open { name, attrs, empty } => {
                let kind = classify(stack.last().copied(), name)?;
                match kind {
                    Kind::Root => {
                        if declared.is_some() {
                            return Err(Fault::SecondRoot);
                        }
                        declared = Some(
                            required(attrs, Needed::Tests)?
                                .parse()
                                .map_err(Fault::Number)?,
                        );
                    }
                    Kind::Case => {
                        current = Some(Case {
                            class: required(attrs, Needed::Classname)?,
                            name: required(attrs, Needed::Name)?,
                            passed: true,
                        });
                    }
                    Kind::Bad => {
                        if let Some(case) = current.as_mut() {
                            case.passed = false;
                        }
                    }
                    Kind::Suite | Kind::Quiet => {}
                }
                if empty {
                    let finished = if kind == Kind::Case {
                        current.take()
                    } else {
                        None
                    };
                    if let Some(case) = finished {
                        cases.file(case)?;
                    }
                } else {
                    if stack.len() >= MAX_DEPTH {
                        return Err(Fault::TooDeep);
                    }
                    stack.push(name);
                }
            }
            Tag::Close(name) => {
                if stack.pop() != Some(name) {
                    return Err(Fault::OutOfOrder);
                }
                let finished = if name == "testcase" {
                    current.take()
                } else {
                    None
                };
                if let Some(case) = finished {
                    cases.file(case)?;
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err(Fault::UnclosedElement);
    }
    let declared = declared.ok_or(Fault::NoRoot)?;
    if declared != cases.list.len() {
        return Err(Fault::Count {
            declared,
            found: cases.list.len(),
        });
    }
    Ok(Report {
        declared,
        cases: cases.list,
    })
}

/// The bounded reader's refusal and the file it refused.
#[derive(Debug, Error)]
#[error("{shown} {cause}")]
struct Refused {
    /// The file, as the command line wrote it.
    shown: String,
    /// The bounded reader's refusal.
    cause: ReadFault,
}

/// Reads the report at `path` through the bounded reader, from its own directory.
fn read_report(path: &Path) -> Result<Report, Fault> {
    let name = path.file_name().ok_or(Fault::Usage)?;
    let root = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        Some(_) | None => Path::new("."),
    };
    let bytes = read_bounded(root, Path::new(name), MAX_REPORT_BYTES).map_err(|cause| {
        Fault::Read(Refused {
            shown: path.display().to_string(),
            cause,
        })
    })?;
    parse(std::str::from_utf8(&bytes).map_err(Fault::Utf8)?)
}

/// `larry junit check <report.xml> <label> <binary id> <name prefix>`: passes when the report
/// holds at least one test of that binary whose name starts with the prefix and every such test
/// passed. Prints one line, then each failing test (at most [`MAX_NAMED`]) and the count of the
/// rest. Returns whether the check passes.
///
/// # Errors
/// A [`JunitError`] when the command line is wrong, the report is missing, oversized, linked,
/// malformed, repeats a test or counts wrong, or the set holds no test.
pub fn run<W: Write>(args: &[OsString], out: &mut W) -> Result<bool, JunitError> {
    let [ref word, ref report, ref label, ref class, ref prefix] = *args else {
        return Err(JunitError(Fault::Usage));
    };
    let (Some(label), Some(class), Some(prefix)) =
        (label.to_str(), class.to_str(), prefix.to_str())
    else {
        return Err(JunitError(Fault::Usage));
    };
    if word != "check" {
        return Err(JunitError(Fault::Usage));
    }
    let report = read_report(Path::new(report)).map_err(JunitError)?;
    let set: Vec<&Case> = report
        .cases
        .iter()
        .filter(|case| case.class == class && case.name.starts_with(prefix))
        .collect();
    if set.is_empty() {
        return Err(JunitError(Fault::Empty));
    }
    let failing: Vec<&Case> = set.iter().copied().filter(|case| !case.passed).collect();
    write_verdict(out, label, &report, &set, &failing)
        .map_err(|cause| JunitError(Fault::Output(cause)))?;
    Ok(failing.is_empty())
}

/// Writes the verdict: the line, then the failing tests the bound allows.
fn write_verdict<W: Write>(
    out: &mut W,
    label: &str,
    report: &Report,
    set: &[&Case],
    failing: &[&Case],
) -> io::Result<()> {
    let verdict = if failing.is_empty() {
        "passed"
    } else {
        "FAILED"
    };
    writeln!(
        out,
        "{label}: {verdict}: {} of {} tests in the set did not pass ({} tests in the report)",
        failing.len(),
        set.len(),
        report.declared
    )?;
    for case in failing.iter().take(MAX_NAMED) {
        writeln!(out, "{label}: did not pass: {}", case.name)?;
    }
    if failing.len() > MAX_NAMED {
        writeln!(
            out,
            "{label}: and {} more",
            failing.len().saturating_sub(MAX_NAMED)
        )?;
    }
    out.flush()
}
