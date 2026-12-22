//! What the one-binary suite promises the people and programs that read it (larry#945).
//!
//! Source: the Cargo Book, "Target auto-discovery" (`autotests = false` drops every target not
//! named in the manifest), the libtest `--list` contract and nextest's filterset reference (a
//! `test()` predicate matches the test's full path, module names included). Requirement: merging
//! 122 test files into one binary loses no test, shifts no scheduling filter, and runs no
//! test of it as a thread beside another in CI. The workflow side is `tests/workflow_promises.rs`. Every
//! check reads the shipped tree or the binary's own `--list`, so a refactor that keeps these
//! promises leaves them green.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::rng::Rng;

/// What every test returns.
pub(crate) type Check<T = ()> = Result<T, Box<dyn Error>>;

/// The repository root.
pub(crate) fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The text of `relative` under the repository root.
pub(crate) fn read(relative: &str) -> Check<String> {
    Ok(fs::read_to_string(root().join(relative))?)
}

/// Every `.rs` file under `dir`, sorted, symlinks never followed.
fn rust_files(dir: &Path) -> Check<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if !kind.is_dir() && path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// The tests this very binary lists, as libtest prints them, with `extra` flags after `--list`.
pub(crate) fn listing(extra: &[&str]) -> Check<Vec<String>> {
    let output = Command::new(std::env::current_exe()?)
        .args(["--list", "--format", "terse"])
        .args(extra)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "the test binary refused --list: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let text = String::from_utf8(output.stdout)?;
    Ok(text
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .map(str::to_owned)
        .collect())
}

/// How often one test name is written in `tests/`, by whether a `cfg` gates it.
#[derive(Default)]
struct Tally {
    /// The files that write it with no gate.
    ungated: Vec<String>,
    /// The files that write it under a gate.
    gated: Vec<String>,
}

/// One `#[test]` function found in the source text.
struct Declared {
    /// The file, relative to `tests/`.
    file: String,
    /// The function's name; none when the scanner cannot read it.
    name: Option<String>,
    /// Whether a feature or platform `cfg` may legitimately leave it out of this build.
    gated: bool,
}

/// The feature names the manifest declares under `[features]`.
fn declared_features(manifest: &str) -> Vec<String> {
    manifest
        .lines()
        .skip_while(|line| line.trim() != "[features]")
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with('['))
        .filter_map(|line| line.split_once('=').map(|(key, _)| key.trim()))
        .filter(|key| !key.is_empty() && !key.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// Whether `predicate` names a feature the manifest declares.
fn declared_feature(predicate: &str, features: &[String]) -> bool {
    predicate
        .strip_prefix("feature = \"")
        .and_then(|rest| rest.strip_suffix('"'))
        .is_some_and(|name| features.iter().any(|feature| feature == name))
}

/// Whether one `cfg` predicate keeps a test in a build the suite runs: a unix platform CI runs
/// on, or a declared feature on or off. Fail closed: `any(`, `all(`, `not(` of a platform and
/// every other spelling count as switching the test off (risk review on larry#1055).
fn builds_somewhere(predicate: &str, features: &[String]) -> bool {
    const PLATFORMS: [&str; 4] = [
        "unix",
        "target_family = \"unix\"",
        "target_os = \"linux\"",
        "target_os = \"macos\"",
    ];
    match predicate
        .strip_prefix("not(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        Some(negated) => declared_feature(negated, features),
        None => PLATFORMS.contains(&predicate) || declared_feature(predicate, features),
    }
}

/// A test is gated only when it carries a `cfg` and every attribute line that mentions `cfg`,
/// `cfg_attr` and the lines of a split attribute included, is one whole `#[cfg(P)]` that builds.
fn gated_by(attributes: &[&str], features: &[String]) -> bool {
    let cfgs: Vec<&str> = attributes
        .iter()
        .map(|line| line.trim())
        .filter(|line| line.contains("cfg"))
        .collect();
    !cfgs.is_empty()
        && cfgs.iter().all(|line| {
            line.strip_prefix("#[cfg(")
                .and_then(|rest| rest.strip_suffix(")]"))
                .is_some_and(|predicate| builds_somewhere(predicate, features))
        })
}

/// `line` without its trailing `//` comment: a comment never gates, declares or ends a test.
fn code_of(line: &str) -> &str {
    match line.split_once("//") {
        Some((code, _)) => code,
        None => line,
    }
}

/// Where `#[test]` stands in `code` outside a string literal.
fn test_attribute(code: &str) -> Option<usize> {
    code.match_indices("#[test]").map(|(at, _)| at).find(|&at| {
        code.get(..at)
            .is_some_and(|before| before.matches('"').count().is_multiple_of(2))
    })
}

/// Whether `code` can sit in the run of attributes before a test: the item above ends at a
/// line closed by `}`, `;` or `{`, never at a blank or comment line.
fn among_attributes(code: &str) -> bool {
    !code.trim().ends_with(['}', ';', '{'])
}

/// Every `#[test]` in `text`, the attributes around it read for a `cfg`. A `#[test]` whose
/// function the scanner cannot read is still declared, with no name, so the guard refuses it
/// instead of dropping it (risk review on larry#1055).
fn declared_tests(text: &str, file: &str, features: &[String]) -> Vec<Declared> {
    let lines: Vec<&str> = text.lines().map(code_of).collect();
    let mut found = Vec::new();
    for (position, line) in lines.iter().enumerate() {
        let Some(at) = test_attribute(line) else {
            continue;
        };
        let (before, from_test) = line.split_at(at);
        let mut attributes: Vec<&str> = lines
            .iter()
            .take(position)
            .rev()
            .take_while(|code| among_attributes(code))
            .copied()
            .collect();
        attributes.push(before);
        let rest = from_test.get("#[test]".len()..);
        let following = lines.iter().skip(position.saturating_add(1)).copied();
        let mut name = None;
        for chunk in rest.into_iter().chain(following) {
            if let Some((attribute, signature)) = chunk.split_once("fn ") {
                attributes.push(attribute);
                name = Some(
                    signature
                        .chars()
                        .take_while(|letter| letter.is_alphanumeric() || *letter == '_')
                        .collect::<String>(),
                )
                .filter(|name| !name.is_empty());
                break;
            }
            if test_attribute(chunk).is_some() || !among_attributes(chunk) {
                break;
            }
            attributes.push(chunk);
        }
        found.push(Declared {
            file: file.to_owned(),
            gated: name.is_some() && gated_by(&attributes, features),
            name,
        });
    }
    found
}

/// The last `::` component of a test path.
fn last_component(path: &str) -> &str {
    match path.rsplit_once("::") {
        Some((_, last)) => last,
        None => path,
    }
}

/// A test path without its top-level module: the name the test had when its file was a binary.
fn as_it_was_a_binary(path: &str) -> &str {
    match path.split_once("::") {
        Some((_, rest)) => rest,
        None => path,
    }
}

/// The agent who deletes a failing module's `mod` line, or puts `#[cfg(any())]` over it, to turn
/// the run green: the test file stays in the tree, and the one binary no longer carries a test
/// it declares. A feature or platform `cfg` is the only reason a test may be absent from a build.
pub(crate) fn no_test_function_in_the_tree_is_missing_from_the_one_binary_and_none_is_ignored()
-> Check {
    let listed = listing(&[])?;
    assert!(
        listed.len() > 1000,
        "the one binary lists the suite, not a fragment: {} tests",
        listed.len()
    );
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for path in &listed {
        counts
            .entry(last_component(path))
            .and_modify(|count| *count = count.saturating_add(1))
            .or_insert(1);
    }
    let features = declared_features(&read("Cargo.toml")?);
    let tests = root().join("tests");
    let mut declared: BTreeMap<String, Tally> = BTreeMap::new();
    let mut unreadable = Vec::new();
    for path in rust_files(&tests)? {
        let relative = path.strip_prefix(&tests)?.to_string_lossy().into_owned();
        if relative == "repository_gates.rs" {
            continue;
        }
        for test in declared_tests(&fs::read_to_string(&path)?, &relative, &features) {
            match test.name {
                Some(name) if test.gated => declared.entry(name).or_default().gated.push(test.file),
                Some(name) => declared.entry(name).or_default().ungated.push(test.file),
                None => unreadable.push(test.file),
            }
        }
    }
    assert!(
        unreadable.is_empty(),
        "a #[test] whose function the guard cannot read, so nothing proves CI runs it: {unreadable:?}"
    );
    let broken = unaccounted(&declared, &counts);
    assert!(
        broken.is_empty(),
        "every listed test is one the scanner read, every ungated one is listed, and a gated \
         name is its own, so no copy stands in for a lost test: {broken:#?}"
    );
    assert_eq!(
        listing(&["--ignored"])?,
        Vec::<String>::new(),
        "an ignored test is never run by the one binary's lane; AGENTS.md forbids #[ignore]"
    );
    Ok(())
}

/// Each name whose listed copies do not account for its declarations: an ungated test listed
/// fewer times than written, a name listed more often than the scanner read it, or a gated name
/// written twice, whose built copy could stand in for a lost one (risk review on larry#1055).
fn unaccounted(declared: &BTreeMap<String, Tally>, counts: &BTreeMap<&str, usize>) -> Vec<String> {
    let mut broken = Vec::new();
    for (name, tally) in declared {
        let built = match counts.get(name.as_str()) {
            Some(&count) => count,
            None => 0,
        };
        let written = tally.ungated.len().saturating_add(tally.gated.len());
        if built < tally.ungated.len() {
            broken.push(format!(
                "{name}: listed {built} times, written ungated in {:?}",
                tally.ungated
            ));
        }
        if !tally.gated.is_empty() && written > 1 {
            broken.push(format!(
                "{name}: gated in {:?} and written {written} times",
                tally.gated
            ));
        }
    }
    for (name, built) in counts {
        let written = match declared.get(*name) {
            Some(tally) => tally.ungated.len().saturating_add(tally.gated.len()),
            None => 0,
        };
        if *built > written {
            broken.push(format!(
                "{name}: listed {built} times, the scanner found it {written} times"
            ));
        }
    }
    broken
}

/// The ledger refuses each way a listed copy stands in for a lost test, and passes an honest tree.
pub(crate) fn the_ledger_refuses_a_stand_in_for_a_lost_test() {
    let tally = |ungated: &[&str], gated: &[&str]| Tally {
        ungated: ungated.iter().map(|file| (*file).to_owned()).collect(),
        gated: gated.iter().map(|file| (*file).to_owned()).collect(),
    };
    let cases: [(&str, Tally, usize, usize); 7] = [
        ("an ungated test listed once", tally(&["a.rs"], &[]), 1, 0),
        (
            "a gated test this build leaves out",
            tally(&[], &["a.rs"]),
            0,
            0,
        ),
        ("a gated test this build lists", tally(&[], &["a.rs"]), 1, 0),
        (
            "an ungated test the binary lost",
            tally(&["b.rs"], &[]),
            0,
            1,
        ),
        (
            "a gated decoy beside a lost test",
            tally(&["b.rs"], &["a.rs"]),
            1,
            1,
        ),
        (
            "a listed copy the scanner never read",
            tally(&["a.rs"], &[]),
            2,
            1,
        ),
        (
            "two ungated copies, one lost",
            tally(&["a.rs", "b.rs"], &[]),
            1,
            1,
        ),
    ];
    for (story, written, built, refusals) in cases {
        let declared = BTreeMap::from([("x".to_owned(), written)]);
        let counts = BTreeMap::from([("x", built)]);
        assert_eq!(unaccounted(&declared, &counts).len(), refusals, "{story}");
    }
    let unknown = BTreeMap::from([("ghost", 1)]);
    assert_eq!(
        unaccounted(&BTreeMap::new(), &unknown).len(),
        1,
        "a listed name never written"
    );
}

/// Seeded source text built from known pieces, each with the gate the scanner must read: plain
/// tests, real feature and platform gates, every way a `cfg` switches a test off while naming a
/// platform (`all(unix, any())`, `not(unix)`, `cfg_attr`, a split attribute, an undeclared
/// feature or OS), a doc comment between attributes, and a `#[test]` that lives in a comment.
pub(crate) fn sim_the_scanner_finds_each_built_test_and_reads_its_gate() -> Check {
    /// What the scanner must read from one piece.
    #[derive(Clone, Copy)]
    enum Read {
        /// No test: the `#[test]` sits in a comment.
        Absent,
        /// A `#[test]` with no function the scanner can name.
        Unnamed,
        /// A named test, gated or not.
        Named(bool),
    }
    use Read::{Absent, Named, Unnamed};
    const PIECES: [(&str, Read); 23] = [
        ("#[test] // flaky on CI\nfn NAME() {}", Named(false)),
        ("#[cfg(unix)]\n#[test] // flaky\nfn NAME() {}", Named(true)),
        (
            "#[test]\n#[cfg(not(unix))] // {\nfn NAME() {}",
            Named(false),
        ),
        ("#[test] #[cfg(unix)] fn NAME() {}", Named(true)),
        ("#[test]\nconst NAME: u8 = 0;", Unnamed),
        ("#[test]\nfn\nNAME() {}", Unnamed),
        (
            "#[cfg(target_os = \"macos\")]\n#[test]\nfn NAME() {}",
            Named(true),
        ),
        (
            "#[cfg(target_family = \"unix\")]\n#[test]\nfn NAME() {}",
            Named(true),
        ),
        (
            "// #[cfg(any())]\n#[cfg(unix)]\n#[test]\nfn NAME() {}",
            Named(true),
        ),
        ("#[test]\nfn NAME() {}", Named(false)),
        (
            "#[cfg(feature = \"rerank\")]\n#[test]\nfn NAME() {}",
            Named(true),
        ),
        (
            "#[cfg(not(feature = \"rerank\"))]\n#[test]\nfn NAME() {}",
            Named(true),
        ),
        ("#[cfg(any())]\n#[test]\nfn NAME() {}", Named(false)),
        (
            "#[test]\n/// doc;\n#[cfg(unix)]\nfn NAME() -> Check {",
            Named(true),
        ),
        ("// #[test]\nfn NAME_noise() {}", Absent),
        (
            "#[test]\n#[cfg(target_os = \"linux\")]\nfn NAME() {}",
            Named(true),
        ),
        (
            "#[cfg(all(unix, any()))]\n#[test]\nfn NAME() {}",
            Named(false),
        ),
        ("#[cfg(not(unix))]\n#[test]\nfn NAME() {}", Named(false)),
        (
            "#[cfg(feature = \"ghost\")]\n#[test]\nfn NAME() {}",
            Named(false),
        ),
        (
            "#[cfg(target_os = \"plan9\")]\n#[test]\nfn NAME() {}",
            Named(false),
        ),
        (
            "#[cfg_attr(unix, cfg(any()))]\n#[cfg(unix)]\n#[test]\nfn NAME() {}",
            Named(false),
        ),
        (
            "#[cfg(all(\n    unix,\n    any()\n))]\n/// x;\n#[cfg(unix)]\n#[test]\nfn NAME() {}",
            Named(false),
        ),
        (
            "#[cfg(unix)]\n#[test]\n#[cfg(any())]\nfn NAME() {}",
            Named(false),
        ),
    ];
    let features = vec!["rerank".to_owned()];
    for seed in 0..300_u64 {
        let mut rng = Rng(seed);
        let mut text = String::new();
        let mut expected: Vec<(Option<String>, bool)> = Vec::new();
        for index in 0..rng.below(8).saturating_add(1) {
            let name = format!("t{seed}_{index}");
            let pick = rng.index(u32::try_from(PIECES.len())?)?;
            let &(piece, gated) = PIECES.get(pick).ok_or("a piece index past the table")?;
            writeln!(text, "{}", piece.replace("NAME", &name))?;
            match gated {
                Absent => {}
                Unnamed => expected.push((None, false)),
                Named(gated) => expected.push((Some(name), gated)),
            }
        }
        let found: Vec<(Option<String>, bool)> = declared_tests(&text, "x.rs", &features)
            .into_iter()
            .map(|test| (test.name, test.gated))
            .collect();
        assert_eq!(found, expected, "seed {seed}: the scanner reads \n{text}");
    }
    Ok(())
}

/// The literal alternatives of every `test(...)` predicate in the nextest settings, with any
/// leading `^` and trailing `$` kept; an alternative that uses another regex feature is left out.
fn scheduling_alternatives(settings: &str) -> Vec<String> {
    let kept: Vec<&str> = settings
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();
    let joined = kept.join("\n");
    let mut text = String::new();
    for (position, piece) in joined.split("\\\n").enumerate() {
        text.push_str(if position == 0 {
            piece
        } else {
            piece.trim_start()
        });
    }
    let mut alternatives = Vec::new();
    let mut rest = text.as_str();
    while let Some((_, after)) = rest.split_once("test(") {
        let (body, tail) = match after.strip_prefix('/') {
            Some(regex) => cut(regex, "/)"),
            None => cut(after, ")"),
        };
        for alternative in body.split('|') {
            let literal = alternative.trim_start_matches('^').trim_end_matches('$');
            let plain = literal
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || letter == '_');
            if plain && !literal.is_empty() {
                alternatives.push(alternative.to_owned());
            }
        }
        rest = tail;
    }
    alternatives
}

/// `text` cut at the first `delimiter`, or the whole text and nothing after it.
fn cut<'text>(text: &'text str, delimiter: &str) -> (&'text str, &'text str) {
    match text.split_once(delimiter) {
        Some(pair) => pair,
        None => (text, ""),
    }
}

/// Whether a nextest literal alternative, anchored or not, selects `path`.
pub(crate) fn selects(alternative: &str, path: &str) -> bool {
    let literal = alternative.trim_start_matches('^').trim_end_matches('$');
    match (alternative.starts_with('^'), alternative.ends_with('$')) {
        (true, true) => path == literal,
        (true, false) => path.starts_with(literal),
        (false, true) => path.ends_with(literal),
        (false, false) => path.contains(literal),
    }
}

/// What each filter alternative selects among `listed`: how many alternatives select a test at
/// all, and a line for each whose selection changes when every test's top-level module name is
/// taken away, the name the test had when its file was a binary.
fn drifted_filters(alternatives: &[String], listed: &[String]) -> (usize, Vec<String>) {
    let mut exercised = 0_usize;
    let mut drifted = Vec::new();
    for alternative in alternatives {
        let now: Vec<&str> = listed
            .iter()
            .map(String::as_str)
            .filter(|path| selects(alternative, path))
            .collect();
        let before: Vec<&str> = listed
            .iter()
            .map(String::as_str)
            .filter(|path| selects(alternative, as_it_was_a_binary(path)))
            .collect();
        if !now.is_empty() {
            exercised = exercised.saturating_add(1);
        }
        if now != before {
            drifted.push(format!(
                "{alternative}: selects {} tests now, {} when each file was its own binary",
                now.len(),
                before.len()
            ));
        }
    }
    (exercised, drifted)
}

/// An agent adds `tests/quit_watch.rs`: nextest matches `test()` against the module path now, so
/// `test(quit)` drags every test of that file into the one-thread `serial-budget` group, and a
/// file named `ten_thousand_x` takes priority 100 for all its tests. A `^`-anchored filter
/// written for a bare test name stops matching at all.
pub(crate) fn a_module_name_never_moves_a_test_into_a_scheduling_filter_or_out_of_one() -> Check {
    let alternatives = scheduling_alternatives(&read(".config/nextest.toml")?);
    assert!(
        alternatives.len() >= 5,
        "the settings' filters were read: {alternatives:?}"
    );
    let (exercised, drifted) = drifted_filters(&alternatives, &listing(&[])?);
    assert!(
        exercised > 0,
        "at least one filter selects a test of the one binary: {alternatives:?}"
    );
    assert!(
        drifted.is_empty(),
        "a module name changed what these .config/nextest.toml filters select: {drifted:#?}"
    );
    Ok(())
}

/// Seeded tests whose module and function names are built so the drift is known before the
/// reader looks: a literal that only the module holds drifts, one that only the function holds
/// does not, and an anchored literal drifts when it names the module's first letters.
pub(crate) fn sim_the_filter_reader_sees_a_module_name_capture_exactly_when_one_was_built() {
    for seed in 0..300_u64 {
        let mut rng = Rng(seed);
        let module = format!("mod{}x", rng.below(900));
        let function = format!("fn{}y", rng.below(900));
        let listed = vec![
            format!("{module}::{function}"),
            format!("other{}::zzz", rng.below(900)),
        ];
        let cases = [
            (module.clone(), true),
            (function.clone(), false),
            (format!("^{module}"), true),
            (format!("^{function}"), true),
            (format!("{function}$"), false),
            (format!("^{module}::{function}$"), true),
            (String::from("^zzz$"), true),
            (String::from("absent_name"), false),
        ];
        for (alternative, drifts) in cases {
            let (_, drifted) = drifted_filters(std::slice::from_ref(&alternative), &listed);
            assert_eq!(
                !drifted.is_empty(),
                drifts,
                "seed {seed}: {alternative} against {listed:?} drifts: {drifted:?}"
            );
        }
    }
}

/// The settings reader keeps a literal alternative, anchored or not, from a regex split over
/// continued lines, drops one that uses another regex feature and a comment's `test(`, and reads
/// a bare `test(name)` too.
pub(crate) fn the_settings_reader_reads_continued_regex_lines_and_bare_names() {
    let settings = "# comment test(not_this)\n[[o]]\nfilter = \"\"\"test(/alpha|beta\\\n|^gamma$|d.l|eps_1/)\"\"\"\n\
                    filter = \"test(quit)\"\n";
    assert_eq!(
        scheduling_alternatives(settings),
        ["alpha", "beta", "^gamma$", "eps_1", "quit"],
        "alternatives across a continued line, anchors kept, regex features dropped"
    );
}

/// The suite is one binary, so `cargo test` would run its ~1,100 tests as threads of one process:
/// one test's working directory, environment, resident set and every fork's open `flock` become
/// every sibling's, and journal sims that pass one process each were refused `Durable(Locked)` on
/// paths no other test owns. Every CI step that runs tests of `it` runs them under nextest, one
/// process per test; the one `cargo test` over `it` prints the journey probes, one thread, after
/// nextest passed them.
pub(crate) fn no_workflow_runs_the_one_binary_as_threads_of_one_process() -> Check {
    let mut threaded = Vec::new();
    for entry in fs::read_dir(root().join(".github/workflows"))? {
        let path = entry?.path();
        let text = fs::read_to_string(&path)?;
        for line in text.lines().map(str::trim) {
            let item = match line.strip_prefix("- ") {
                Some(item) => item,
                None => line,
            };
            let Some(command) = item.strip_prefix("run: ") else {
                continue;
            };
            let gates = command.contains("--test repository_gates");
            let probes = command.contains("--test-threads 1") && command.contains("--test it ");
            if command.contains("cargo test") && !gates && !probes {
                threaded.push(format!("{}: {command}", path.display()));
            }
        }
    }
    assert!(
        threaded.is_empty(),
        "these run tests of the one binary as threads of one process: {threaded:#?}"
    );
    Ok(())
}

/// Merging the test files into one binary loses no test, hides none behind a `cfg` or `#[ignore]`,
/// and moves none into or out of a scheduling filter: the checks below, each with its own story.
#[test]
fn no_test_is_lost_hidden_or_rescheduled_by_the_one_binary() -> Check {
    no_test_function_in_the_tree_is_missing_from_the_one_binary_and_none_is_ignored()?;
    sim_the_scanner_finds_each_built_test_and_reads_its_gate()?;
    the_ledger_refuses_a_stand_in_for_a_lost_test();
    a_module_name_never_moves_a_test_into_a_scheduling_filter_or_out_of_one()?;
    sim_the_filter_reader_sees_a_module_name_capture_exactly_when_one_was_built();
    the_settings_reader_reads_continued_regex_lines_and_bare_names();
    Ok(())
}
