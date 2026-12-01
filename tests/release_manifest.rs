//! The published manifest (larry#884, ADR 0242): Larry is on crates.io as `lgwks_larry` 0.0.3,
//! below 1.0 by the Director's order (2026-12-01: "without a v1 semver", "V0.0.3 approved"),
//! and its library keeps the name `larry_demo`, so every binary and test imports it unchanged.
//! Source: the Cargo manifest format (`package.name`, `package.version`, `lib.name`) and
//! Semantic Versioning 2.0.0 item 4 (major version zero is for initial development).

/// The package is `lgwks_larry` at 0.0.3: below 1.0, and the version the Director approved.
#[test]
fn the_published_package_names_and_version_are_lgwks_larry_0_0_3() {
    assert_eq!(env!("CARGO_PKG_NAME"), "lgwks_larry", "the crates.io name");
    assert_eq!(env!("CARGO_PKG_VERSION"), "0.0.3", "the approved version");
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
