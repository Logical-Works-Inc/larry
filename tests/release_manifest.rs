//! The published manifest (larry#884, ADR 0242): Larry is on crates.io as `lgwks_larry`, below
//! 1.0 by the Director's order (2026-12-01: "without a v1 semver", "V0.0.3 approved"; 0.0.4 by
//! the 2026-12-02 order "update crates release"; 0.0.5 by the 2026-12-04 order "then make a new
//! release", larry#917), and its library carries the package's own name, so a consumer who adds
//! the package with no rename writes `lgwks_larry::embed` (larry#872, ADR 0259 proposed).
//! Source: the Cargo manifest format (`package.name`, `package.version`, `lib.name`) and
//! Semantic Versioning 2.0.0 item 4 (major version zero is for initial development).
//!
//! The package also ships one entry point (Director 2026-12-02, larry#903): `cargo install`
//! must install `larry` alone, so the fixture driver, the local CI tool and the reranker are
//! not binaries of the published package.

use std::error::Error;
use std::process::Command;

use lgwks_std::json::{self, Value};

/// The strings of a JSON array, or none.
fn strings(value: Option<&Value>) -> Vec<&str> {
    match value.and_then(Value::as_array) {
        Some(items) => items.iter().filter_map(Value::as_str).collect(),
        None => Vec::new(),
    }
}

/// The binary targets `cargo install --path .` would install with the package's default
/// features, sorted: a target with required features not in `default` is not installed.
fn installed_binaries(metadata: &Value) -> Result<Vec<String>, Box<dyn Error>> {
    let packages = metadata
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("cargo metadata holds no packages")?;
    let package = packages
        .iter()
        .find(|package| package.get("name").and_then(Value::as_str) == Some(env!("CARGO_PKG_NAME")))
        .ok_or("cargo metadata does not hold this package")?;
    let default = strings(
        package
            .get("features")
            .and_then(|features| features.get("default")),
    );
    let targets = package
        .get("targets")
        .and_then(Value::as_array)
        .ok_or("cargo metadata holds no targets")?;
    let mut installed = Vec::new();
    for target in targets {
        let kinds = strings(target.get("kind"));
        if !kinds.contains(&"bin") {
            continue;
        }
        let required = strings(target.get("required-features"));
        if required.iter().all(|feature| default.contains(feature)) {
            installed.push(
                target
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or("a binary target has no name")?
                    .to_owned(),
            );
        }
    }
    installed.sort();
    Ok(installed)
}

/// Requirement: `cargo install --path . --locked` installs one binary, `larry`, the only
/// entry point a consumer runs (Director 2026-12-02, larry#903). Source: the Cargo manifest
/// format, `cargo metadata --no-deps` (`targets[].kind`, `targets[].required-features`,
/// `features.default`). Adversarial: a new `src/bin/*.rs` or `[[bin]]` appears here first.
#[test]
fn the_installed_binary_set_is_only_larry() -> Result<(), Box<dyn Error>> {
    let output = Command::new(std::env::var_os("CARGO").ok_or("CARGO is not set")?)
        .args(["metadata", "--no-deps", "--locked", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()?;
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = json::from_slice(&output.stdout)?;
    assert_eq!(
        installed_binaries(&metadata)?,
        ["larry"],
        "the installed package builds one entry point"
    );
    Ok(())
}

use std::fs;

/// The package is `lgwks_larry` at 0.0.5: below 1.0, and the version the Director ordered.
#[test]
fn the_published_package_is_lgwks_larry_at_the_approved_version() {
    assert_eq!(env!("CARGO_PKG_NAME"), "lgwks_larry", "the crates.io name");
    assert_eq!(env!("CARGO_PKG_VERSION"), "0.0.5", "the approved version");
    assert_eq!(env!("CARGO_PKG_VERSION_MAJOR"), "0", "never a v1 semver");
    assert_eq!(
        env!("CARGO_CRATE_NAME"),
        "it",
        "the one test binary of the package (larry#945)"
    );
    assert!(
        std::any::type_name::<lgwks_larry::embed::Outcome>().starts_with("lgwks_larry::embed::"),
        "the library imports under the package's name"
    );
}

/// One crate (the Director, 2026-12-05: "1 RUNTIME 1 CRATE", ADR 0253): the runtime and the
/// contracts are modules of `lgwks_larry`, and the repository holds no other package.
#[test]
fn the_runtime_and_the_contracts_ship_inside_the_one_crate() {
    assert!(
        std::any::type_name::<lgwks_larry::runtime::RuntimeSettings>()
            .starts_with("lgwks_larry::runtime::"),
        "the runtime is larry::runtime"
    );
    assert!(
        std::any::type_name::<lgwks_larry::contracts::ids::TenantId>()
            .starts_with("lgwks_larry::contracts::ids::"),
        "the contracts are larry::contracts"
    );
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("crates");
    assert!(!crates.exists(), "no second package: {}", crates.display());
}

/// What every manifest test returns; setup failures propagate.
type ManifestResult = Result<(), Box<dyn std::error::Error>>;

/// The old demo name, built in parts so this file itself stays free of it.
fn old_demo_name() -> String {
    ["larry", "_", "demo"].concat()
}

/// The body of the manifest's `[lib]` section, empty when the manifest has none.
fn lib_section(manifest: &str) -> Vec<&str> {
    let lines = manifest
        .lines()
        .skip_while(|line| line.trim() != "[lib]")
        .skip(1);
    let mut body = Vec::new();
    for line in lines {
        if line.trim_start().starts_with('[') {
            break;
        }
        body.push(line);
    }
    body
}

/// The quoted value of a `name = "..."` line, when the line holds one.
fn quoted_name(line: &str) -> Option<String> {
    let value = line.trim().strip_prefix("name =")?.trim();
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    Some(String::from(inner))
}

/// Every regular file under `dir`, appended to `out`; a tree past the bounds is refused
/// rather than read without end.
fn collect_files(
    dir: &std::path::Path,
    out: &mut Vec<std::path::PathBuf>,
    depth: usize,
) -> ManifestResult {
    const MAX_DEPTH: usize = 16;
    const MAX_FILES: usize = 4_096;
    if depth > MAX_DEPTH {
        return Err(format!("a tree deeper than {MAX_DEPTH}: {}", dir.display()).into());
    }
    let next = depth.checked_add(1).ok_or("the depth counter overflowed")?;
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if fs::symlink_metadata(&path)?.is_dir() {
            collect_files(&path, out, next)?;
        } else {
            out.push(path);
        }
        assert!(
            out.len() <= MAX_FILES,
            "over {MAX_FILES} files under the tree"
        );
    }
    Ok(())
}

/// The library target is named for its package, and no Larry source says the old demo name
/// (larry#872): a person who adds the package with no rename writes `lgwks_larry::embed`,
/// like every crate that keeps Cargo's default (`tokio`, `serde`, ripgrep's `grep-*`). The
/// files are read through this test, never through a shell.
#[test]
fn the_library_target_is_the_package_name_and_no_source_says_the_old_demo_name() -> ManifestResult {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = fs::read_to_string(root.join("Cargo.toml"))?;
    for line in lib_section(&manifest) {
        if let Some(name) = quoted_name(line) {
            assert_eq!(
                name,
                env!("CARGO_PKG_NAME"),
                "the [lib] section names its target for the package"
            );
        }
    }
    let mut files = Vec::new();
    for dir in ["src", "tests", "benches"] {
        let dir = root.join(dir);
        if dir.is_dir() {
            collect_files(&dir, &mut files, 0)?;
        }
    }
    files.push(root.join("README.md"));
    files.push(root.join("docs/embedding.md"));
    let needle = old_demo_name();
    let mut offenders = Vec::new();
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    for file in &files {
        let bytes = fs::read(file)?;
        assert!(
            bytes.len() <= MAX_BYTES,
            "{} is past {MAX_BYTES} bytes",
            file.display()
        );
        if bytes
            .windows(needle.len())
            .any(|part| part == needle.as_bytes())
        {
            offenders.push(file.strip_prefix(root)?.display().to_string());
        }
    }
    assert!(offenders.is_empty(), "{offenders:?} still says {needle:?}");
    Ok(())
}

/// The self dev-dependency that turns `fixture` on is keyed by the package's own name and
/// renames nothing: cargo-deny's krates 0.22 panicked on `larry_fixture = { package = ... }`,
/// so `cargo deny check advisories` failed on PR #936 (larry#872).
#[test]
fn the_self_dev_dependency_is_keyed_by_the_package_name_for_cargo_deny() -> ManifestResult {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = fs::read_to_string(root.join("Cargo.toml"))?;
    let selves: Vec<&str> = manifest
        .lines()
        .filter(|line| line.contains("path = \".\""))
        .collect();
    assert_eq!(selves.len(), 1, "one self dev-dependency: {selves:?}");
    for line in selves {
        let key = line.split('=').next().map(str::trim);
        assert_eq!(
            key,
            Some(env!("CARGO_PKG_NAME")),
            "keyed by the package: {line}"
        );
        assert!(!line.contains("package ="), "no rename: {line}");
    }
    Ok(())
}
