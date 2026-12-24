//! Adversarial controls of the pieces `validate` reads a section with (larry#554): the heading
//! search, the execution section and its allocation, the crash plan and the report body.
//! Source: GOVERNANCE.md, "What the executable gates check" (larry#53). Requirement: a lookalike
//! heading, a second crash line, a repeated case or an unknown case is read exactly as the
//! checker names it.

use std::collections::BTreeSet;

#[cfg(unix)]
use lgwks_std::hash;

use super::inventory::inspect_inventories;
#[cfg(unix)]
use super::report_body;
use super::sim_support::{SimResult, with_patterns};
#[cfg(unix)]
use super::sim_support::{loaded, whole_of};
use super::tests::missing_estate_pins;
use super::{crash_cases, crash_errors, execution_allocated, execution_section, find_heading};

/// The IDs named, as the owned set `execution_allocated` returns.
fn ids(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| String::from(*name)).collect()
}

/// A heading counts only when no word character follows it, and the section runs from the first
/// `## Cell 11` to the first `## Cell 12` after it.
#[test]
fn sim_a_lookalike_heading_never_bounds_the_execution_section() {
    let found = |text| find_heading(text, "## Cell 11", 0);
    assert_eq!(found("## Cell 11\n"), Some(0));
    assert_eq!(found("## Cell 11"), Some(0));
    assert_eq!(found("## Cell 110\n## Cell 11.\n"), Some(12));
    assert_eq!(found("## Cell 11x\n"), None);
    assert_eq!(found("## Cell 11_\n"), None);
    assert_eq!(found("## Cell 11é\n"), None);
    assert_eq!(found(""), None);
    assert_eq!(
        find_heading("## Cell 11\n## Cell 11\n", "## Cell 11", 1),
        Some(11)
    );
    assert_eq!(find_heading("short", "## Cell 11", 99), None);

    assert_eq!(execution_section("no cells"), None);
    assert_eq!(execution_section("## Cell 11\n"), None);
    assert_eq!(execution_section("## Cell 12\n## Cell 11\n"), None);
    assert_eq!(execution_section("## Cell 11\n## Cell 120\n"), None);
    assert_eq!(
        execution_section("a\n## Cell 11\nb\n## Cell 12\n"),
        Some("## Cell 11\nb\n")
    );
}

/// A cell allocates the falsifiers in its row's last column and the list it says it owns, and
/// nothing outside the section or in another column.
#[test]
fn sim_only_a_cells_own_column_and_list_allocate_a_falsifier() -> SimResult {
    let spec = "| C09 | before | E09 |\n## Cell 11\n| C00 | E08 in prose | E01 E02 |\nC01 owns E03/E04. C02 also owns E05; E06 is only named.\n## Cell 12\n| C10 | after | E10 |\nC03 owns E11.\n";
    with_patterns(|patterns| {
        assert_eq!(
            execution_allocated(spec, patterns),
            ids(&["E01", "E02", "E03", "E04", "E05"])
        );
        assert_eq!(execution_allocated("no cells", patterns), ids(&[]));
        Ok(())
    })?;
    Ok(())
}

/// The crash plan is one line; none or two read as an empty plan. A repeated, unknown or empty
/// plan is invalid, a tenth of the falsifiers is the floor, and each case must name a fault.
#[test]
fn sim_a_doctored_crash_plan_is_refused_by_each_rule() -> SimResult {
    const INVALID: &str = "invalid planned crash inventory";
    const FRACTION: &str = "planned crash fraction below 10 percent";
    let mut spec = String::new();
    for number in 1..=60 {
        let action = if number <= 6 {
            "Kill the process"
        } else {
            "Read a skill"
        };
        let row = format!("| E{number:02} | {action} |\n");
        spec.push_str(&row);
    }
    with_patterns(|patterns| {
        let split = crash_cases("planned_crash_cases: E01  E02\n", patterns);
        assert_eq!(split, ["E01", "E02"]);
        for log in [
            "",
            "planned_crash_cases: E01\nplanned_crash_cases: E02\n",
            "  planned_crash_cases: E01\n",
        ] {
            assert_eq!(crash_cases(log, patterns).len(), 0, "{log:?}");
        }

        let inventories = inspect_inventories(&spec, patterns, &mut Vec::new());
        let judged = |cases: &[&str]| {
            let owned: Vec<String> = cases.iter().map(|case| String::from(*case)).collect();
            let mut errors = Vec::new();
            crash_errors(&spec, &owned, &inventories, patterns, &mut errors);
            errors
        };
        assert_eq!(
            judged(&["E01", "E02", "E03", "E04", "E05", "E06"]),
            Vec::<String>::new()
        );
        assert_eq!(judged(&["E01", "E02", "E03", "E04", "E05"]), [FRACTION]);
        assert_eq!(
            judged(&["E01", "E02", "E03", "E04", "E05", "E05", "E06"]),
            [INVALID]
        );
        assert_eq!(judged(&[]), [INVALID, FRACTION]);
        assert_eq!(
            judged(&["E01", "E02", "E03", "E04", "E05", "E99"]),
            [
                String::from(INVALID),
                String::from("planned crash case lacks fault action: E99")
            ]
        );
        assert_eq!(
            judged(&["E01", "E02", "E03", "E04", "E05", "E07"]),
            ["planned crash case lacks fault action: E07"]
        );
        Ok(())
    })?;
    Ok(())
}

/// The report body names its scope, every count, the crash plan and the BLAKE3 digest of each
/// document's exact bytes.
#[cfg(unix)]
#[test]
fn sim_the_report_body_digests_the_documents_it_judged() -> SimResult {
    let documents = loaded()?;
    let spec = whole_of(&documents, "specification.md")?;
    let readme = documents.get("README.md").ok_or("README.md")?;
    let digest = hash::blake3(readme.as_bytes()).to_hex();
    let crash = [String::from("E01")];
    with_patterns(|patterns| {
        let inventories = inspect_inventories(&spec, patterns, &mut Vec::new());
        let body = report_body(&documents, &inventories, &crash);
        assert_eq!(
            body.get("scope").and_then(|value| value.as_str()),
            Some("document structure only; runtime and human results NOT RUN")
        );
        for &(label, count) in &inventories.counts {
            let recorded = body
                .get("counts")
                .and_then(|counts| counts.get(label))
                .and_then(|value| value.as_u64());
            assert_eq!(recorded, u64::try_from(count).ok(), "{label}");
        }
        assert_eq!(
            body.get("planned_crash_cases"),
            Some(&lgwks_std::json::json!(["E01"]))
        );
        assert_eq!(
            body.get("blake3")
                .and_then(|digests| digests.get("README.md"))
                .and_then(|value| value.as_str()),
            Some(digest.as_str())
        );
        Ok(())
    })?;
    Ok(())
}

/// The documents that name the locked estate releases (INVARIANTS: every lgwks_* pin is the
/// newest release, and the documents name the locked ones) are each named in one failure, so a
/// bump learns every document it still owes in one run. Source: larry#841, where the lgwks_runtime
/// 10.1.0 bump took one box run per document because the first missing pin ended the check.
#[test]
fn a_bump_that_misses_every_document_names_each_one_in_one_failure() {
    let lock = "name = \"lgwks_std\"\nversion = \"5.1.0\"\n\nname = \"lgwks_runtime\"\nversion = \"10.1.0\"\n\n\
                name = \"lgwks_ast\"\nversion = \"6.1.1\"\n\nname = \"lgwks_deps\"\nversion = \"8.0.0\"\n";
    let old_sweep = "all at their newest release: 5.1.0, 10.0.3, 6.1.1, 8.0.0 on 2026-11-28)";
    let old_plan = "| Newest estate pins | lgwks_std 5.1.0, lgwks_runtime 10.0.3, lgwks_ast 6.1.1 and lgwks_deps 8.0.0 |";
    let old_manifest = "lgwks_std = { version = \"=5.1.0\" }\nlgwks_runtime = { version = \"=10.0.3\" }\n\
                        lgwks_ast = { version = \"=6.1.1\" }\nlgwks_deps = { version = \"=8.0.0\" }\n";
    let old_ship =
        "- [x] lgwks_std 5.1.0, lgwks_runtime 10.0.3, lgwks_ast 6.1.1, lgwks_deps 8.0.0\n";
    let missing = missing_estate_pins(lock, old_sweep, old_plan, old_manifest, old_ship);
    assert_eq!(
        missing.len(),
        4,
        "the sweep, the manifest, the plan and the checklist: {missing:#?}"
    );
    for document in [
        "cargo-sweep.md",
        "root manifest",
        "product plan",
        "ship checklist",
    ] {
        assert!(
            missing.iter().any(|entry| entry.contains(document)),
            "{document} is named among {missing:#?}"
        );
    }
    let new_sweep = old_sweep.replace("10.0.3", "10.1.0");
    let new_plan = old_plan.replace("10.0.3", "10.1.0");
    let new_manifest = old_manifest.replace("10.0.3", "10.1.0");
    let new_ship = old_ship.replace("10.0.3", "10.1.0");
    let none = missing_estate_pins(lock, &new_sweep, &new_plan, &new_manifest, &new_ship);
    assert!(
        none.is_empty(),
        "documents that name the lock pass: {none:#?}"
    );
    let unticked = new_ship.replace("- [x]", "- [ ]");
    let open = missing_estate_pins(lock, &new_sweep, &new_plan, &new_manifest, &unticked);
    assert_eq!(
        open.len(),
        1,
        "an unticked line names no release: {open:#?}"
    );
    assert!(
        open.iter()
            .all(|entry| entry.contains("ship checklist") && entry.contains("lgwks_ast 6.1.1")),
        "the checklist entry names every release it lacks: {open:#?}"
    );
    let lost = missing_estate_pins(lock, "", "", &new_manifest, &new_ship);
    assert_eq!(
        lost.len(),
        2,
        "a sweep line or ruling that is gone is named: {lost:#?}"
    );
    let caret = new_manifest.replace("\"=10.1.0\"", "\"10.1.0\"");
    let loose = missing_estate_pins(lock, &new_sweep, &new_plan, &caret, &new_ship);
    assert_eq!(loose.len(), 1, "a caret pin is no exact pin: {loose:#?}");
}

/// Whether `readme` installs `version` with `toolchain`: exactly one line starts `cargo ` and
/// holds `install --git`, it starts `cargo +<toolchain> install --git `, and it names
/// `--tag v<version>` followed by a space, so a longer tag with the same start never passes.
fn installs(readme: &str, toolchain: &str, version: &str) -> bool {
    let start = format!("cargo +{toolchain} install --git ");
    let wanted = format!("--tag v{version} ");
    let mut lines = readme
        .lines()
        .filter(|line| line.starts_with("cargo ") && line.contains("install --git"));
    lines
        .next()
        .is_some_and(|line| line.starts_with(&start) && line.contains(&wanted))
        && lines.next().is_none()
}

/// The `channel` that `rust-toolchain.toml` pins, read from its one `channel = "..."` line.
fn pinned_channel(toml: &str) -> Option<&str> {
    let line = toml.lines().find(|line| line.starts_with("channel"))?;
    let (_, rest) = line.split_once('"')?;
    let (channel, _) = rest.split_once('"')?;
    Some(channel)
}

/// The README's `cargo +<toolchain> install --git --tag` line
/// (<https://doc.rust-lang.org/cargo/commands/cargo-install.html>) names the package version,
/// the one `larry mcp` reports as its `serverInfo` version, and the compiler
/// `rust-toolchain.toml` pins, since `cargo install --git` never reads that file
/// (<https://rust-lang.github.io/rustup/overrides.html>). Source: larry#856, where the package
/// still said 0.1.0 after 300 merged pull requests, and larry#858, where the plain line failed
/// in 3.7 s on a box whose default compiler is older than 1.100.
#[test]
fn the_readme_installs_the_tag_of_this_version() -> SimResult {
    let version = env!("CARGO_PKG_VERSION");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = std::fs::read_to_string(root.join("README.md"))?;
    let toml = std::fs::read_to_string(root.join("rust-toolchain.toml"))?;
    let toolchain = pinned_channel(&toml).ok_or("rust-toolchain.toml pins no channel")?;
    assert!(
        installs(&readme, toolchain, version),
        "README.md must hold one `cargo +{toolchain} install --git` line, naming --tag v{version}"
    );
    assert_eq!(pinned_channel("channel = \"9.8.7\"\n"), Some("9.8.7"));
    assert_eq!(pinned_channel("profile = \"minimal\"\n"), None);
    let line = "cargo +9.8.7 install --git u --tag v1.2.3 --locked\n";
    assert!(installs(line, "9.8.7", "1.2.3"), "the one line passes");
    for (broken, why) in [
        (line.replace("v1.2.3", "v1.2.4"), "another tag"),
        (line.replace("v1.2.3", "v1.2.30"), "a longer tag"),
        (line.replace("+9.8.7", "+9.8.6"), "another toolchain"),
        (line.replace("+9.8.7 ", ""), "no toolchain"),
        (format!("{line}{line}"), "two lines"),
        (
            format!("{line}cargo install --git u --tag v1.2.3 --locked\n"),
            "a second, plain line",
        ),
        (
            String::from("run `cargo +9.8.7 install --git u --tag v1.2.3 `\n"),
            "no install line",
        ),
    ] {
        assert!(!installs(&broken, "9.8.7", "1.2.3"), "{why} fails");
    }
    Ok(())
}
