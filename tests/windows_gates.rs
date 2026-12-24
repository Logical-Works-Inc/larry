//! `tests/windows_gates.txt` names every suite Windows does not run, with the reason and the
//! larry#1068 stage that brings it back, and agrees with the source in both directions.
//!
//! Source: larry#1068, "one checked list of what does not run there and why"; the Rust Reference,
//! "Conditional compilation" and "The path attribute". Requirement: no `cfg` takes a test from
//! Windows without a row, and no row outlives its `cfg`. The gates are read from the source, so
//! the Linux and macOS jobs refuse a missing row as well as the Windows one.

use crate::gate_reader::{Built, ROOTS, built};
use crate::temp_dir::TempDir;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

/// What a check returns.
type Check<T = ()> = Result<T, Box<dyn Error>>;

/// The list, whose rows are `<target> <path>` under a `[stage] reason` line.
const LIST: &str = include_str!("windows_gates.txt");

/// The larry#1068 stages that bring a suite back. `none` keeps a suite whose subject only a Unix
/// host has.
const STAGES: [&str; 8] = [
    "state storage",
    "handle-relative directories",
    "process launch",
    "kernel confinement",
    "own git and servers",
    "model commands",
    "clean stop",
    "none",
];

/// What the integration binary holds on `os`, by its source.
pub(crate) fn integration(os: &'static str) -> Check<Built> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it.rs");
    built(&root, os, cfg!(feature = "rerank"))
}

/// What a gate keeps from the system this binary runs on: nothing, but on Windows.
#[derive(Default)]
pub(crate) struct Kept {
    /// The source files of the binary Linux compiles and this system does not.
    pub(crate) files: BTreeSet<PathBuf>,
    /// The tests of the same kind.
    tests: BTreeSet<String>,
}

impl Kept {
    /// Whether the gates keep a test of the top-level module `name`.
    pub(crate) fn holds(&self, name: &str) -> bool {
        let below = format!("{name}::");
        self.tests.iter().any(|test| test.starts_with(&below))
    }
}

/// What the gates keep out of this integration binary, its files by their real path.
pub(crate) fn kept_from_here() -> Check<Kept> {
    let mut kept = Kept::default();
    if cfg!(windows) {
        let (here, linux) = (integration("windows")?, integration("linux")?);
        for file in linux.files.difference(&here.files) {
            kept.files.insert(fs::canonicalize(file)?);
        }
        kept.tests = linux.tests.difference(&here.tests).cloned().collect();
    }
    Ok(kept)
}

/// What keeps `test` from Windows: the outermost module a `cfg` takes away, when nothing of that
/// name runs there, else the test alone. So a module declared once for each system hides none.
fn gate_of(test: &str, windows: &Built) -> String {
    let above = test
        .match_indices("::")
        .filter_map(|(at, _)| test.get(..at));
    for module in above.filter(|module| windows.off.contains(*module)) {
        let below = format!("{module}::");
        if !windows.tests.iter().any(|kept| kept.starts_with(&below)) {
            return module.to_owned();
        }
    }
    test.to_owned()
}

/// The gate of every test Linux or macOS holds and Windows does not.
fn gates(root: &Path) -> Check<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    for rerank in [false, true] {
        let windows = built(root, "windows", rerank)?;
        for os in ["linux", "macos"] {
            let other = built(root, os, rerank)?;
            for test in other.tests.difference(&windows.tests) {
                found.insert(gate_of(test, &windows));
            }
        }
    }
    Ok(found)
}

/// The rows of `list`, each `<target> <path>`, with the stage that brings it back.
fn rows(list: &str) -> Check<BTreeMap<String, String>> {
    let mut rows = BTreeMap::new();
    let mut stage = None;
    for line in list.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((named, reason)) = line.strip_prefix('[').and_then(|rest| rest.split_once(']'))
        {
            if !STAGES.contains(&named) || reason.trim().is_empty() {
                return Err(format!("no larry#1068 stage and reason in `{line}`").into());
            }
            stage = Some(named.to_owned());
            continue;
        }
        let stage = stage.clone().ok_or("a row before any stage")?;
        if rows.insert(line.to_owned(), stage).is_some() {
            return Err(format!("`{line}` is listed twice").into());
        }
    }
    Ok(rows)
}

/// Every gate with no row and every row with no gate.
fn disagreements(gates: &BTreeSet<String>, rows: &BTreeMap<String, String>) -> Vec<String> {
    let unlisted = gates
        .iter()
        .filter(|gate| !rows.contains_key(*gate))
        .map(|gate| format!("unlisted: {gate}"));
    let stale = rows
        .keys()
        .filter(|row| !gates.contains(*row))
        .map(|row| format!("no such gate: {row}"));
    unlisted.chain(stale).collect()
}

/// The list and the source agree, both ways, for every binary that holds a test.
#[test]
fn every_suite_windows_does_not_run_is_listed_and_every_row_is_a_gate() -> Check {
    let package = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = BTreeSet::new();
    for (target, _, root) in ROOTS {
        for gate in gates(&package.join(root))? {
            found.insert(format!("{target} {gate}"));
        }
    }
    let wrong = disagreements(&found, &rows(LIST)?);
    assert!(
        wrong.is_empty(),
        "tests/windows_gates.txt and the source disagree (larry#1068): {wrong:#?}"
    );
    Ok(())
}

/// Each way a `cfg` takes a test from Windows is seen, each that does not is no gate, and a list
/// is refused for a missing row, a stale row, a double row, an unknown stage and a stage with no
/// reason.
#[test]
fn a_hidden_gate_a_stale_row_and_a_bad_stage_are_each_refused() -> Check {
    let tree = TempDir::new()?;
    let source = "mod shared;\n#[cfg(unix)]\nmod whole;\n#[cfg(unix)]\nmod helper;\n\
        #[path = \"odd/name.rs\"]\n#[cfg(not(windows))]\nmod renamed;\n\
        #[cfg(any(\n    target_os = \"linux\",\n    target_os = \"macos\"\n))]\nmod inline {\n    \
        mod deep;\n}\n\n#[cfg(windows)]\nmod only;\n#[test]\nfn after() {}\n";
    let test = "#[test]\nfn one() {}\n";
    // A source quoted in a literal, plain or raw, declares nothing, and one that ends in a
    // backslash still ends.
    let quoted = "#[test]\nfn one() {}\nconst A: &str = r\"\\\";\nconst B: &str = \"\\\"\n#[cfg(unix)]\nmod lost;\n\";\n\
        const C: char = '\"';\nconst D: &str = r#\"\"\n#[cfg(unix)]\nmod gone;\n\"#;\n\
        #[cfg(unix)]\n#[test]\nfn two() {}\n";
    let files = [
        ("root.rs", source),
        (
            "shared.rs",
            "mod below;\n#[cfg(target_os = \"macos\")]\n#[test]\nfn mac() {}\n#[test]\n\
             #[cfg(all(test, unix))]\npub(crate) fn held() {}\n#[cfg(unix)]\nfn no_test() {}\n",
        ),
        (
            "shared/below.rs",
            "#[cfg(all(test, not(windows)))]\nmod tests {\n    #[test]\n    fn t() {}\n}\n",
        ),
        ("whole.rs", "#[cfg(unix)]\n#[test]\nfn one() {}\n"),
        ("helper/mod.rs", "fn no_test() {}\n"),
        ("odd/name.rs", "mod beside;\n"),
        ("odd/beside.rs", test),
        ("inline/deep.rs", test),
        ("only.rs", quoted),
    ];
    for (name, text) in files {
        let path = tree.path().join(name);
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, text)?;
    }
    let root = tree.path().join("root.rs");
    let found = gates(&root)?;
    let want = [
        "inline",
        "renamed",
        "shared::below::tests",
        "shared::held",
        "shared::mac",
        "whole",
    ];
    assert_eq!(
        found,
        want.map(str::to_owned).into(),
        "the gates of the tree"
    );
    let on = built(&root, "windows", false)?.tests;
    assert_eq!(
        on,
        ["after", "only::one"].map(str::to_owned).into(),
        "what Windows keeps"
    );

    let good = format!("[none] why\n{}\n", want.join("\n"));
    assert_eq!(disagreements(&found, &rows(&good)?), Vec::<String>::new());
    let stale = format!("{good}gone\n");
    assert_eq!(
        disagreements(&found, &rows(&stale)?),
        ["no such gate: gone"]
    );
    let short = good.replace("whole\n", "");
    assert_eq!(disagreements(&found, &rows(&short)?), ["unlisted: whole"]);
    for bad in [
        "whole\n",
        "[none] why\na\na\n",
        "[later] why\na\n",
        "[none]\na\n",
    ] {
        assert!(rows(bad).is_err(), "refused: {bad:?}");
    }

    for hidden in [
        "#![cfg(unix)]\n",
        "#[cfg(strange)]\nmod only;\n",
        "#[cfg_attr(unix, test)]\nfn f() {}\n",
    ] {
        fs::write(&root, hidden)?;
        assert!(gates(&root).is_err(), "refused, never guessed: {hidden:?}");
    }
    Ok(())
}

/// A module declared once for each system, an included file and a predicate on an include each
/// show the tests Windows does not run, and an attribute that hides a test is refused.
#[test]
fn a_paired_module_an_include_and_an_ignore_hide_nothing() -> Check {
    let tree = TempDir::new()?;
    let test = "#[test]\nfn one() {}\n";
    let files = [
        (
            "root.rs",
            "#[cfg(unix)]\n#[path = \"u.rs\"]\nmod imp;\n#[cfg(windows)]\n#[path = \"w.rs\"]\n\
             mod imp;\n#[cfg(unix)]\nmod inl {\n    #[test]\n    fn t() {}\n}\n\
             #[cfg(not(unix))]\nmod inl {}\n#[cfg(unix)]\nmod same {\n    #[test]\n    fn t() {}\n\
             }\n#[cfg(windows)]\nmod same {\n    #[test]\n    fn t() {}\n}\nmod holder;\n\
             mod inside {\n    include!(\"deep/part.rs\");\n}\n#[cfg(unix)]\n\
             std::include!(\"only.rs\");\n",
        ),
        ("u.rs", "#[test]\nfn both() {}\n#[test]\nfn lost() {}\n"),
        ("w.rs", "#[test]\nfn both() {}\n"),
        ("holder.rs", "include!(\"deep/part.rs\");\n"),
        (
            "deep/part.rs",
            "mod beside;\n#[cfg(target_os = \"linux\")]\n#[test]\nfn held() {}\n",
        ),
        ("deep/beside.rs", test),
        ("only.rs", test),
    ];
    for (name, text) in files {
        let path = tree.path().join(name);
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, text)?;
    }
    let root = tree.path().join("root.rs");
    let want = ["holder::held", "imp::lost", "inl", "inside::held", "one"];
    assert_eq!(gates(&root)?, want.map(str::to_owned).into(), "the gates");
    let kept = [
        "holder::beside::one",
        "imp::both",
        "inside::beside::one",
        "same::t",
    ];
    assert_eq!(
        built(&root, "windows", false)?.tests,
        kept.map(str::to_owned).into(),
        "what Windows keeps"
    );

    for hidden in [
        "#[cfg_attr(windows, ignore)]\n#[test]\nfn f() {}\n",
        "#[cfg_attr(windows, ignore = \"why\")]\n#[test]\nfn f() {}\n",
        "#[cfg_attr(all(windows, test), allow(dead_code), ignore)]\n#[test]\nfn f() {}\n",
        "#[cfg_attr(unix, cfg(test))]\nmod only;\n",
        "#![cfg_attr(windows, cfg(unix))]\n",
        "#[cfg_attr(windows, path = \"w.rs\")]\nmod imp;\n",
        "#[ignore]\n#[test]\nfn f() {}\n",
        "#[ignore = \"why\"]\n#[test]\nfn f() {}\n",
    ] {
        fs::write(&root, hidden)?;
        assert!(gates(&root).is_err(), "refused: {hidden:?}");
    }
    fs::write(&root, format!("#[cfg_attr(test, derive(Debug))]\n{test}"))?;
    assert_eq!(gates(&root)?, BTreeSet::new(), "a derive hides nothing");
    Ok(())
}
