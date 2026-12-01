---
type: ADR
title: "ADR 0242: Larry publishes as lgwks_larry 0.0.3"
description: Why Larry's three packages go to crates.io as lgwks_larry, lgwks_larry_contracts and lgwks_larry_runtime at 0.0.3 with their library names kept.
resource: /docs/adr/0242-larry-publishes-as-lgwks-larry.md
tags: [larry, adr, release, crates-io]
generated: {by: claude-code, at: 2026-12-01}
verified: {by: claude-code, method: cargo package of the three crates with verify, and the manifest test, 2026-12-01}
status: accepted
stale_after: 2027-06-01
sources: [larry#884, larry#882, ADR 0241, "https://semver.org/#spec-item-4", "https://doc.rust-lang.org/cargo/reference/manifest.html"]
---

# 0242: Larry publishes as lgwks_larry 0.0.3

Status: accepted, 2026-12-01 (larry#884).

## Context

The Director (2026-12-01): "put a version of Larry on crates.io without a v1 semver", "V0.0.3
approved". moo embeds Larry through `embed::run` (ADR 0241) and needs it by version. Every
package said `publish = false`, and the license was a `LicenseRef`, which crates.io refuses.

## Decision

- The packages are `lgwks_larry`, `lgwks_larry_contracts` and `lgwks_larry_runtime`, all 0.0.3:
  the estate's `lgwks_` prefix, and major version zero (SemVer 2.0.0 item 4).
- The library names stay `larry_demo`, `larry_contracts` and `larry_runtime`, and the
  workspace dependencies keep their keys through `package = ...`, so no source line changes.
  moo writes `larry = { package = "lgwks_larry", version = "0.0.3" }`.
- `license-file = "LICENSE"`: HL3-FULL plus Part B is not an SPDX license, so the file goes up.
- `lgwks_larry` includes only `src`, `assets`, `Cargo.toml`, `LICENSE` and `README.md`: 324
  files, 1.6 MiB compressed. Tests, docs and tooling stay in git.
- Publish leaves first (contracts, runtime, then lgwks_larry), then tag `<package>-v0.0.3`.

## Consequences

- moo and any other product take Larry by version; `cargo install lgwks_larry` installs `larry`.
- An uploaded version cannot be withdrawn, so each later release is a new 0.0.x until the
  Director names 1.0.
- The `larry-demo` fixture binary keeps its name through an explicit `[[bin]]`.

## Rejected

- `larry-demo`: the name reads as the demo fixture and breaks the prefix of every published
  estate crate.
- Renaming the library to `lgwks_larry`: every binary and test names `larry_demo`, and a
  consumer's dependency rename gives the same import at no cost.
- 1.0.0: the Director forbids a v1 semver.

## Falsifiers

- `tests/release_manifest.rs` `the_published_package_names_and_version_are_lgwks_larry_0_0_3`.
- `cargo package --locked -p lgwks_larry_contracts -p lgwks_larry_runtime -p lgwks_larry`
  builds each tarball from its own files.
