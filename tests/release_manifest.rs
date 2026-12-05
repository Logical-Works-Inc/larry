//! The published manifest (larry#884, ADR 0242): Larry is on crates.io as `lgwks_larry`, below
//! 1.0 by the Director's order (2026-12-01: "without a v1 semver", "V0.0.3 approved"; 0.0.4 by
//! the 2026-12-02 order "update crates release"; 0.0.5 by the 2026-12-04 order "then make a new
//! release", larry#917), and its library keeps the name `larry_demo`, so every binary and test
//! imports it unchanged.
//! Source: the Cargo manifest format (`package.name`, `package.version`, `lib.name`) and
//! Semantic Versioning 2.0.0 item 4 (major version zero is for initial development).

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
