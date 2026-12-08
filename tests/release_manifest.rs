//! The published manifest (larry#884, ADR 0242): Larry is on crates.io as `lgwks_larry`, below
//! 1.0 by the Director's order (2026-12-01: "without a v1 semver", "V0.0.3 approved"; 0.0.4 by
//! the 2026-12-02 order "update crates release"; 0.0.5 by the 2026-12-04 order "then make a new
//! release", larry#917), and its library keeps the name `larry_demo`, so every binary and test
//! imports it unchanged.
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

/// The package is `lgwks_larry` at 0.0.5: below 1.0, and the version the Director ordered.
#[test]
fn the_published_package_is_lgwks_larry_at_the_approved_version() {
    assert_eq!(env!("CARGO_PKG_NAME"), "lgwks_larry", "the crates.io name");
    assert_eq!(env!("CARGO_PKG_VERSION"), "0.0.5", "the approved version");
    assert_eq!(env!("CARGO_PKG_VERSION_MAJOR"), "0", "never a v1 semver");
    assert_eq!(
        env!("CARGO_CRATE_NAME"),
        "release_manifest",
        "a test target of the package"
    );
    assert!(
        std::any::type_name::<larry_demo::embed::Outcome>().starts_with("larry_demo::embed::"),
        "the library still imports as larry_demo"
    );
}

/// One crate (the Director, 2026-12-05: "1 RUNTIME 1 CRATE", ADR 0253): the runtime and the
/// contracts are modules of `lgwks_larry`, and the repository holds no other package.
#[test]
fn the_runtime_and_the_contracts_ship_inside_the_one_crate() {
    assert!(
        std::any::type_name::<larry_demo::runtime::RuntimeSettings>()
            .starts_with("larry_demo::runtime::"),
        "the runtime is larry::runtime"
    );
    assert!(
        std::any::type_name::<larry_demo::contracts::ids::TenantId>()
            .starts_with("larry_demo::contracts::ids::"),
        "the contracts are larry::contracts"
    );
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("crates");
    assert!(!crates.exists(), "no second package: {}", crates.display());
}
