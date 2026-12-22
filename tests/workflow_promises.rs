//! What the workflows promise after the suite became one binary (larry#945).
//!
//! Source: GitHub's workflow loader (a file it cannot parse starts none of its jobs), YAML 1.2
//! section 7.3.3 (a plain scalar may not end in a `:` indicator), nextest's filterset reference
//! and `taiki-e/install-action`'s manifest fallback. Requirement: every workflow loads, each
//! test lane selects the tests it names under whichever runner it gets, no second lane builds the
//! suite again, and the advisory checker is the pinned release or the job fails. That the binary
//! holds every test file is `tests/it_root.rs`.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::rng::Rng;

/// What every check returns.
pub(crate) type Check<T = ()> = Result<T, Box<dyn Error>>;

/// The repository root.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The text of `relative` under the repository root.
pub(crate) fn read(relative: &str) -> Check<String> {
    Ok(fs::read_to_string(root().join(relative))?)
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

/// Whether a literal filter alternative, anchored or not, selects `path`.
fn selects(alternative: &str, path: &str) -> bool {
    let literal = alternative.trim_start_matches('^').trim_end_matches('$');
    match (alternative.starts_with('^'), alternative.ends_with('$')) {
        (true, true) => path == literal,
        (true, false) => path.starts_with(literal),
        (false, true) => path.ends_with(literal),
        (false, false) => path.contains(literal),
    }
}

/// The lines of one job of a workflow: from its `  key:` header to the next job's header.
pub(crate) fn job_lines(text: &str, key: &str) -> Vec<String> {
    let header = format!("  {key}:");
    let mut inside = false;
    let mut body = Vec::new();
    for line in text.lines() {
        if line == header {
            inside = true;
            continue;
        }
        let top_level = line.starts_with("  ")
            && !line.starts_with("   ")
            && !line.trim().is_empty()
            && !line.trim_start().starts_with('#');
        if inside && top_level {
            break;
        }
        if inside {
            body.push(line.to_owned());
        }
    }
    body
}

/// The keys of every job of a workflow.
fn job_keys(text: &str) -> Vec<String> {
    let mut inside = false;
    let mut keys = Vec::new();
    for line in text.lines() {
        if line == "jobs:" {
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(key) = line
            .strip_prefix("  ")
            .filter(|rest| !rest.starts_with(' ') && !rest.starts_with('#'))
            .and_then(|rest| rest.strip_suffix(':'))
        {
            keys.push(key.to_owned());
        }
    }
    keys
}

/// `line` without a leading `- ` list marker.
fn without_dash(line: &str) -> &str {
    match line.strip_prefix("- ") {
        Some(rest) => rest,
        None => line,
    }
}

/// The command lines that start `cargo `, without their `run:` or `- run:` prefix, a trailing
/// backslash continuation joined to the line after it.
fn cargo_commands(lines: &[String]) -> Vec<String> {
    let mut commands = Vec::new();
    let mut carried = String::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let item = without_dash(trimmed);
        let bare = match item.strip_prefix("run: ") {
            Some(command) => command,
            None => item,
        };
        if carried.is_empty() && !bare.starts_with("cargo ") {
            continue;
        }
        if let Some(head) = bare.strip_suffix('\\') {
            carried.push_str(head.trim_end());
            carried.push(' ');
        } else {
            carried.push_str(bare);
            commands.push(std::mem::take(&mut carried));
        }
    }
    commands
}

/// A shell word without its surrounding quotes.
fn unquoted(word: &str) -> &str {
    word.trim_matches(|quote| quote == '\'' || quote == '"')
}

/// The text before a ` #` comment.
fn before_comment(value: &str) -> &str {
    match value.split_once(" #") {
        Some((kept, _)) => kept.trim(),
        None => value,
    }
}

/// Whether the nextest filterset `expression` (`test(/^x/)`, `test(~x)`, `test(x)`) selects `path`.
fn filterset_selects(expression: &str, path: &str) -> bool {
    let Some(body) = expression
        .strip_prefix("test(")
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };
    if let Some(regex) = body
        .strip_prefix('/')
        .and_then(|rest| rest.strip_suffix('/'))
    {
        return selects(regex, path);
    }
    if let Some(exact) = body.strip_prefix('=') {
        return path == exact;
    }
    path.contains(body.trim_start_matches('~'))
}

/// The macOS journey leg runs the same PTY journeys whether its nextest was installed or built
/// from source, and prints the probe numbers; an agent moves the probe tests into the `probes`
/// module and the probe filter selects none, which cargo reports as success with 0 tests run.
pub(crate) fn the_macos_lane_selects_the_same_journeys_under_both_runners_and_prints_every_probe()
-> Check {
    let listed = listing(&[])?;
    let journeys: Vec<&str> = listed
        .iter()
        .map(String::as_str)
        .filter(|path| path.starts_with("e2e_journey::"))
        .collect();
    assert!(
        journeys.len() >= 50,
        "the PTY journeys are in the one binary: {}",
        journeys.len()
    );
    let ci = read(".github/workflows/ci.yml")?;
    let lane = cargo_commands(&job_lines(&ci, "e2e-journey-macos"));
    assert_eq!(
        lane.len(),
        3,
        "nextest, nextest built from source, and the probes once more uncaptured: {lane:?}"
    );
    let nextest = lane
        .iter()
        .find(|command| command.starts_with("cargo nextest run"))
        .ok_or("the lane has no nextest command")?;
    let expression = nextest
        .split_once(" -E ")
        .map(|(_, rest)| unquoted(rest.trim()))
        .ok_or("the nextest command names no filterset")?;
    let by_nextest: Vec<&str> = listed
        .iter()
        .map(String::as_str)
        .filter(|path| filterset_selects(expression, path))
        .collect();
    assert_eq!(
        by_nextest, journeys,
        "nextest selects exactly the PTY journeys: {expression}"
    );
    let built = lane
        .iter()
        .find(|command| command.starts_with("cargo install cargo-nextest"))
        .ok_or("the lane has no nextest built from source for a failed install")?;
    let fallback = built
        .split_once(" -E ")
        .map(|(_, rest)| unquoted(rest.trim()))
        .ok_or("the source-built nextest names no filterset")?;
    assert_eq!(
        fallback, expression,
        "the source-built nextest selects exactly what the installed one does"
    );
    let probes = lane
        .iter()
        .find(|command| command.contains("--nocapture"))
        .ok_or("the lane prints no probes")?;
    let probe_filter = probes
        .split_whitespace()
        .map(unquoted)
        .next_back()
        .ok_or("the probe command is empty")?;
    let by_probe: Vec<&str> = listed
        .iter()
        .map(String::as_str)
        .filter(|path| path.contains(probe_filter))
        .collect();
    let named_probe: Vec<&str> = journeys
        .iter()
        .copied()
        .filter(|path| path.contains("probe"))
        .collect();
    assert!(
        !named_probe.is_empty() && by_probe == named_probe,
        "the uncaptured step runs every journey probe and nothing else: {probe_filter} selects {by_probe:?}, the probes are {named_probe:?}"
    );
    Ok(())
}

/// The macOS runner has 15 minutes and three cores: `cargo nextest run -p lgwks_larry -E ...`
/// filters what runs, never what builds, so it also compiles the library's unit-test binary and
/// `repository_gates` that it then runs none of (measured: `cargo nextest list -p lgwks_larry -E
/// 'test(/^e2e_journey::/)'` lists the `it`, `repository_gates`, `bin/larry` and library test
/// binaries, 72 matching in the first and none in the rest, and built the other three in 74 s).
pub(crate) fn the_macos_lane_compiles_only_the_binary_it_runs() -> Check {
    let ci = read(".github/workflows/ci.yml")?;
    let lane = cargo_commands(&job_lines(&ci, "e2e-journey-macos"));
    assert!(!lane.is_empty(), "the macOS lane runs cargo");
    let wide: Vec<&String> = lane
        .iter()
        .filter(|command| !command.contains("--test it"))
        .collect();
    assert!(
        wide.is_empty(),
        "these macOS commands build every test target of the package, not the one binary they run: {wide:?}"
    );
    Ok(())
}

/// A plain YAML scalar GitHub cannot load: it ends with `:`, or holds `: `. Block scalars (`|`,
/// `>`), quoted and flow values, comments and keys with no value are read as they are. Tab
/// indentation is refused too. Returns the one-based line number and text of each.
fn unloadable_lines(text: &str) -> Vec<(usize, String)> {
    let mut block_indent: Option<usize> = None;
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        let indent = line.len().saturating_sub(trimmed.len());
        if let Some(open) = block_indent {
            if trimmed.is_empty() || indent > open {
                continue;
            }
            block_indent = None;
        }
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        let number = index.saturating_add(1);
        if line
            .chars()
            .take_while(|letter| letter.is_whitespace())
            .any(|letter| letter == '\t')
        {
            found.push((number, line.trim().to_owned()));
            continue;
        }
        let item = without_dash(trimmed);
        let key_indent = if item.len() == trimmed.len() {
            indent
        } else {
            indent.saturating_add(2)
        };
        let Some((key, value)) = item.split_once(':') else {
            continue;
        };
        let key_ok = !key.is_empty()
            && key
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || "_.-".contains(letter));
        let value = match value.strip_prefix(' ') {
            Some(spaced) => spaced.trim(),
            None if value.is_empty() => "",
            None => continue,
        };
        if !key_ok {
            continue;
        }
        let value = before_comment(value);
        if value.starts_with('|') || value.starts_with('>') {
            block_indent = Some(key_indent);
            continue;
        }
        let opens_something = value
            .chars()
            .next()
            .is_none_or(|first| "'\"[{&*!".contains(first));
        if !opens_something && (value.ends_with(':') || value.contains(": ")) {
            found.push((number, trimmed.to_owned()));
        }
    }
    found
}

/// The files of `.github/workflows`, whatever their extension: GitHub loads `.yml` and `.yaml`.
fn workflow_files() -> Check<Vec<(String, String)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(root().join(".github/workflows"))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            files.push((name, fs::read_to_string(entry.path())?));
        }
    }
    files.sort();
    Ok(files)
}

/// A pull request whose `ci.yml` GitHub cannot parse starts none of its jobs: the check list shows
/// only the other workflows, every verdict that matters is absent, and the red run is named after
/// the file path. The cause once was `run: cargo test ... --test it e2e_journey::`, a plain scalar
/// that ends in a colon (larry#1055, run 50925982603: no jobs, "workflow file issue").
pub(crate) fn every_workflow_value_is_a_scalar_github_loads() -> Check {
    let mut unloadable = Vec::new();
    for (name, text) in workflow_files()? {
        for (number, line) in unloadable_lines(&text) {
            unloadable.push(format!("{name}:{number}: {line}"));
        }
    }
    assert!(
        unloadable.is_empty(),
        "GitHub rejects the whole workflow for these lines, so no job of it runs: {unloadable:#?}"
    );
    let committed = "      - run: cargo test --locked -p lgwks_larry --test it e2e_journey::\n";
    assert_eq!(
        unloadable_lines(committed).len(),
        1,
        "the reader flags the line that cost larry#1055 its whole ci workflow"
    );
    let quoted = "      - run: cargo test --locked -p lgwks_larry --test it 'e2e_journey::'\n";
    assert!(
        unloadable_lines(quoted).is_empty(),
        "the quoted spelling is loadable"
    );
    Ok(())
}

/// A seeded document whose every line's verdict is known from how the line was built, not from
/// the reader: plain scalars that end in a colon or hold `: ` are bad; quoted, flow, block-scalar
/// bodies, comments and keys with no value are fine, whatever colons they carry.
pub(crate) fn sim_the_reader_flags_exactly_the_lines_built_to_be_unloadable() -> Check {
    for seed in 0..200_u64 {
        let mut rng = Rng(seed);
        let mut document = String::from("jobs:\n  work:\n    steps:\n");
        let mut expected = Vec::new();
        let mut line_count = 3_usize;
        let lines = rng.index(12)?.saturating_add(4);
        for _ in 0..lines {
            let word = format!("w{}", rng.below(10_000));
            let (text, bad) = match rng.below(9) {
                0 => (format!("      - run: cargo test --test it {word}\n"), false),
                1 => (
                    format!("      - run: cargo test --test it {word}::\n"),
                    true,
                ),
                2 => (
                    format!("      - run: cargo test --test it '{word}::'\n"),
                    false,
                ),
                3 => (format!("        name: step {word}: and more\n"), true),
                4 => (format!("        # run: cargo {word}::\n"), false),
                5 => (format!("        env: {{ A: '{word}:' }}\n"), false),
                6 => (format!("        run: {word} # trailing: comment\n"), false),
                7 => (format!("        if: ${{{{ a == '{word}' }}}}\n"), false),
                _ => (String::from("        with:\n"), false),
            };
            line_count = line_count.saturating_add(1);
            if bad {
                expected.push(line_count);
            }
            document.push_str(&text);
        }
        document.push_str("        run: |\n          echo bad: here::\n          x: two::\n");
        document.push_str("      - uses: x\n");
        let flagged: Vec<usize> = unloadable_lines(&document)
            .into_iter()
            .map(|(number, _)| number)
            .collect();
        assert_eq!(
            flagged, expected,
            "seed {seed}: the reader flags what the line builder made unloadable, and only that"
        );
    }
    Ok(())
}

/// The agent who re-creates the deleted lane as `sim.yaml`, `simulation.yml` or a job in a new
/// file passes a check that looks only for `sim.yml`: the suite builds again beside `test`, which
/// is the 4 minutes larry#945 removed. The governance and verdict workflows build only the gates.
pub(crate) fn only_the_known_workflows_run_tests_and_the_gate_workflows_build_only_the_gates()
-> Check {
    const KNOWN: [&str; 4] = [
        "ci.yml",
        "governance.yml",
        "mutants.yml",
        "mutants-verdict.yml",
    ];
    for (name, text) in workflow_files()? {
        let runs_tests = text.contains("cargo test")
            || text.contains("cargo nextest")
            || text.contains("cargo llvm-cov");
        assert!(
            !runs_tests || KNOWN.contains(&name.as_str()),
            "{name} builds and runs the suite beside `test`; a new lane belongs in ci.yml's one build"
        );
    }
    for name in ["governance.yml", "mutants-verdict.yml"] {
        let text = read(&format!(".github/workflows/{name}"))?;
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let commands = cargo_commands(&lines);
        let runs: Vec<&String> = commands
            .iter()
            .filter(|run| run.starts_with("cargo test") || run.starts_with("cargo nextest"))
            .collect();
        assert!(!runs.is_empty(), "{name} runs its gate");
        for run in runs {
            assert!(
                run.contains("--test repository_gates"),
                "{name} builds the whole suite for a gate that needs one target: {run}"
            );
        }
    }
    let ci = read(".github/workflows/ci.yml")?;
    let mut running: Vec<String> = Vec::new();
    for key in job_keys(&ci) {
        let commands = cargo_commands(&job_lines(&ci, &key));
        let tests = commands
            .iter()
            .any(|run| run.starts_with("cargo test") || run.starts_with("cargo nextest run"));
        if tests {
            running.push(key);
        }
    }
    running.sort();
    assert_eq!(
        running,
        ["e2e-journey-macos", "test"],
        "ci.yml builds the suite for Linux only in `test`, and once for the Seatbelt path on macOS"
    );
    assert!(
        job_lines(&ci, "test")
            .iter()
            .any(|line| line.trim() == "name: test and simulation (${{ matrix.part }})"),
        "the Linux job runs every sim_ simulation sim.yml ran, and its check says so"
    );
    Ok(())
}

/// Every `uses:` of every workflow is a full commit, never a tag a maintainer can move: the new
/// `cargo-deny` installer is a third-party action that now supplies the advisory verdict's binary.
pub(crate) fn every_action_in_every_workflow_is_pinned_to_a_full_commit() -> Check {
    let mut loose = Vec::new();
    let mut seen = 0_usize;
    for (name, text) in workflow_files()? {
        for line in text.lines() {
            let line = without_dash(line.trim());
            let Some(used) = line.strip_prefix("uses: ") else {
                continue;
            };
            let used = before_comment(used);
            if used.starts_with("./") {
                continue;
            }
            seen = seen.saturating_add(1);
            let pinned = used.split_once('@').is_some_and(|(_, reference)| {
                reference.len() == 40 && reference.chars().all(|digit| digit.is_ascii_hexdigit())
            });
            if !pinned {
                loose.push(format!("{name}: {used}"));
            }
        }
    }
    assert!(seen > 10, "the workflows' actions were read: {seen}");
    assert!(
        loose.is_empty(),
        "actions not pinned to a commit: {loose:?}"
    );
    Ok(())
}

/// The advisory scan decides a merge: its checker is the pinned release, never compiled on the
/// runner, and a failed install fails the job. `taiki-e/install-action` answers a version its
/// pinned revision's manifest lacks by `cargo-binstall` and, failing that, `cargo install` from
/// source, the 98 s the comment says the job no longer pays: that pinned revision (2026-11-03)
/// lists cargo-deny only up to 0.20.2, and 0.22.0 was released 2026-11-19.
pub(crate) fn the_advisory_checker_is_a_pinned_prebuilt_release_never_a_source_build() -> Check {
    let ci = read(".github/workflows/ci.yml")?;
    let text = job_lines(&ci, "advisories").join("\n");
    let (_, after) = text
        .split_once("tool: cargo-deny@")
        .ok_or("the advisories job installs no cargo-deny through the installer")?;
    let version = after
        .lines()
        .next()
        .ok_or("no version after the tool name")?
        .trim();
    let parts: Vec<&str> = version.split('.').collect();
    assert!(
        parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.chars().all(|digit| digit.is_ascii_digit())),
        "the checker version is exact (major.minor.patch), never a range or `latest`: {version}"
    );
    assert!(
        !text.contains("continue-on-error") && !text.contains("|| true"),
        "a checker that failed to install or run is a failed job, never a pass"
    );
    assert!(
        text.lines().any(|line| line.trim() == "fallback: none"),
        "the installer must not fall back to cargo-binstall or a source build when its manifest lacks {version}: set `fallback: none` and pin an installer revision that lists it"
    );
    let install = text.find("cargo-deny@").ok_or("no install")?;
    let scan = text
        .find("cargo deny check advisories")
        .ok_or("the job runs no advisory scan")?;
    assert!(install < scan, "the checker is installed before it scans");
    Ok(())
}

/// A rule that names a deleted workflow sends the next agent to recreate it:
/// `docs/invariants/05-workspace-1.md` still lists `sim.yml` among the files that install the
/// compiler. Every workflow file name the live rule documents give must exist under `.github/`.
pub(crate) fn the_live_rule_documents_name_only_workflows_that_exist() -> Check {
    let mut live = vec![
        PathBuf::from("INVARIANTS.md"),
        PathBuf::from("AGENTS.md"),
        PathBuf::from("GOVERNANCE.md"),
        PathBuf::from("CONTRIBUTING.md"),
    ];
    for folder in ["docs/invariants", "docs/codebook"] {
        for entry in fs::read_dir(root().join(folder))? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                live.push(path.strip_prefix(root())?.to_path_buf());
            }
        }
    }
    let mut present = Vec::new();
    let mut pending = vec![root().join(".github")];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            } else {
                present.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    let mut missing = Vec::new();
    for document in &live {
        let text = fs::read_to_string(root().join(document))?;
        let words =
            text.split(|letter: char| !(letter.is_ascii_alphanumeric() || "_-./".contains(letter)));
        for word in words {
            let named = word.ends_with(".yml") || word.ends_with(".yaml");
            if named && !word.contains('/') && !present.iter().any(|file| file == word) {
                missing.push(format!("{}: {word}", document.display()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "live rules name workflow files that are not in .github/: {missing:?}"
    );
    Ok(())
}

/// Every workflow file loads in GitHub, pins each action to a commit, and the live rule documents
/// name only workflows that exist: the checks below, each with its own story.
#[test]
fn every_workflow_loads_pins_its_actions_and_is_named_only_where_it_exists() -> Check {
    every_workflow_value_is_a_scalar_github_loads()?;
    sim_the_reader_flags_exactly_the_lines_built_to_be_unloadable()?;
    every_action_in_every_workflow_is_pinned_to_a_full_commit()?;
    the_live_rule_documents_name_only_workflows_that_exist()?;
    Ok(())
}

/// The macOS lane builds only `it`, selects exactly the PTY journeys under either nextest, and prints
/// every probe: the checks below, each with its own story.
#[test]
fn the_macos_lane_builds_and_runs_only_the_journeys_of_the_one_binary() -> Check {
    the_macos_lane_selects_the_same_journeys_under_both_runners_and_prints_every_probe()?;
    the_macos_lane_compiles_only_the_binary_it_runs()?;
    Ok(())
}

/// `cargo test` runs the one binary's tests as threads of one process, which share a working
/// directory, an environment and every fork's open `flock`: journal sims were refused
/// `Durable(Locked)` on paths no other test owns. Every step that runs tests of `it` uses nextest;
/// the one `cargo test` over `it` prints the journey probes, one thread, after nextest passed them.
fn no_workflow_runs_the_one_binary_as_threads_of_one_process() -> Check {
    let mut threaded = Vec::new();
    for (name, text) in workflow_files()? {
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        for command in cargo_commands(&lines) {
            let gates = command.contains("--test repository_gates");
            let probes = command.contains("--test-threads 1") && command.contains("--test it ");
            if command.contains("cargo test") && !gates && !probes {
                threaded.push(format!("{name}: {command}"));
            }
        }
    }
    assert!(
        threaded.is_empty(),
        "these run tests of the one binary as threads of one process: {threaded:#?}"
    );
    Ok(())
}

/// Only `ci.yml` runs the suite, under nextest, one process per test, and the gate workflows build
/// only the gates: the checks below, each with its own story.
#[test]
fn the_suite_runs_once_each_test_in_its_own_process() -> Check {
    only_the_known_workflows_run_tests_and_the_gate_workflows_build_only_the_gates()?;
    no_workflow_runs_the_one_binary_as_threads_of_one_process()?;
    Ok(())
}
