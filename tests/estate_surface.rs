//! Larry names `lgwks_runtime` only through the surface that carries its compatibility promise.
//!
//! Source: the `lgwks_runtime` crate docs and `src/kernel.rs` (logicalworks-crates#526, #845,
//! #1016): `script!`, `app` and `kernel` are the supported surface, and every other module is
//! `#[doc(hidden)]` support code with no promise, so a minor release may move it. The deps audit
//! of 2026-11-24 found 20 sources that named the support paths of `kernel`'s own modules.
//! Requirement: no Rust source of any workspace member names a `kernel` module by its support
//! path, and the members this test walks are the members the root manifest declares.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use lgwks_std::fs::{WalkOptions, walk_dir};

/// What every test returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The modules `lgwks_runtime::kernel` re-exports. Each support path beside it carries no promise.
const KERNEL_MODULES: [&str; 9] = [
    "broker",
    "cap",
    "clock",
    "dist_lease",
    "effect",
    "gate",
    "journal",
    "retry",
    "skew",
];

/// The workspace members: the root package alone, one crate (ADR 0253).
const MEMBERS: [&str; 1] = [""];

/// The repository root.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The support-path spellings, built here so this file never names one.
fn support_paths() -> Vec<String> {
    KERNEL_MODULES
        .iter()
        .map(|module| format!("lgwks_runtime::{module}::"))
        .collect()
}

/// Every `name:line` of `text` that names one of `spellings`.
fn named_in(name: &str, text: &str, spellings: &[String]) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter(|&(_, line)| {
            spellings
                .iter()
                .any(|spelling| line.contains(spelling.as_str()))
        })
        .map(|(index, _)| format!("{name}:{}", index.saturating_add(1)))
        .collect()
}

/// Every `file:line` of a Rust source under `bases` that names one of `spellings`.
fn named_lines(bases: &[PathBuf], spellings: &[String]) -> Result<Vec<String>, Box<dyn Error>> {
    let mut found = Vec::new();
    for base in bases {
        for path in walk_dir(base, &WalkOptions::default())? {
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let text = fs::read_to_string(&path)?;
            found.extend(named_in(&path.display().to_string(), &text, spellings));
        }
    }
    Ok(found)
}

#[test]
fn larry_names_lgwks_runtime_only_through_its_supported_paths() -> TestResult {
    let manifest = fs::read_to_string(root().join("Cargo.toml"))?;
    assert!(
        !manifest.contains("members ="),
        "the root manifest declares members this test does not walk"
    );
    let bases: Vec<PathBuf> = MEMBERS
        .iter()
        .flat_map(|member| ["src", "tests"].map(|dir| root().join(member).join(dir)))
        .collect();
    let found = named_lines(&bases, &support_paths())?;
    assert!(
        found.is_empty(),
        "name these through lgwks_runtime::kernel: {found:?}"
    );
    Ok(())
}

/// The estate's app edge ends `larry serve`'s TLS (larry#930, ADR 0259): `lgwks_runtime` is taken
/// with its `tls` feature, `Tls::from_pem` builds the settings, `App::serve_tls` serves them,
/// and the manifest names no direct `rustls` edge and the tree holds no second front.
#[test]
fn the_estate_edge_owns_serve_tls_and_no_direct_rustls_edge() -> TestResult {
    let manifest = fs::read_to_string(root().join("Cargo.toml"))?;
    let bot = manifest
        .lines()
        .find(|line| line.starts_with("lgwks_runtime = { workspace = true, features = ["))
        .ok_or("the larry package takes lgwks_runtime with its features")?;
    assert!(
        bot.contains("\"tls\""),
        "lgwks_runtime is taken with its tls feature: {bot}"
    );
    let direct: Vec<&str> = manifest
        .lines()
        .filter(|line| line.starts_with("rustls"))
        .collect();
    assert!(
        direct.is_empty(),
        "the direct rustls edge is gone: {direct:?}"
    );
    let settings = fs::read_to_string(root().join("src").join("serve").join("tls.rs"))?;
    assert!(
        settings.contains("Tls::from_pem"),
        "the certificate and key become the estate's Tls"
    );
    let host = fs::read_to_string(root().join("src").join("serve.rs"))?;
    assert!(
        host.contains("serve_tls"),
        "the host serves through App::serve_tls"
    );
    assert!(
        !root().join("src").join("serve").join("front.rs").exists(),
        "the second TLS front is gone with the direct edge"
    );
    Ok(())
}

#[test]
fn a_support_path_is_found_and_a_kernel_or_app_path_is_not() {
    let spellings = support_paths();
    let support = format!("use std::fmt;\nuse lgwks_runtime::{}::Clock;\n", "clock");
    assert_eq!(
        named_in("a.rs", &support, &spellings),
        ["a.rs:2"],
        "the support path is found on its own line"
    );
    let supported = "use lgwks_runtime::kernel::clock::Clock;\nuse lgwks_runtime::app::App;\n";
    assert!(
        named_in("b.rs", supported, &spellings).is_empty(),
        "a kernel or app path is the supported surface"
    );
    let every: String = KERNEL_MODULES
        .iter()
        .map(|module| format!("lgwks_runtime::{module}::Item\n"))
        .collect();
    assert_eq!(
        named_in("c.rs", &every, &spellings).len(),
        KERNEL_MODULES.len(),
        "every kernel module's support path is found"
    );
}
