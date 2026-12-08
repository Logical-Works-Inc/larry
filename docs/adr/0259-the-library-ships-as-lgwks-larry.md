---
type: ADR
title: "ADR 0259: the library ships under its package's name, lgwks_larry"
description: Why the lgwks_larry library target drops its larry_demo name so a consumer who adds the package with no rename writes lgwks_larry::embed.
resource: /docs/adr/0259-the-library-ships-as-lgwks-larry.md
tags: [larry, adr, release, crates-io, naming]
generated: {by: claude-code, at: 2026-12-08}
verified: {by: claude-code, method: the release-manifest test failing on main's source, then passing on the renamed tree, 2026-12-08}
status: accepted
stale_after: 2027-06-01
sources: [larry#872, larry#884, larry#882, ADR 0242, "https://doc.rust-lang.org/cargo/reference/cargo-targets.html", "https://github.com/tokio-rs/tokio/blob/master/README.md"]
---

# 0259: the library ships under its package's name, lgwks_larry

Status: accepted by the Director, 2026-12-08 (larry#872).
Approved-By: AskUserQuestion d47124da-eb64-4dab-8432-2ff044a424eb/toolu_01Q2WJYho8gxfy4czc7qFncZ
Director answer: "Accept (Recommended)"

## Context

ADR 0242 put Larry on crates.io as `lgwks_larry` and kept the library target's name
`larry_demo` from the demo days, on the argument that a consumer's dependency rename
gives the same import at no cost. larry#872 names the cost: the published production
library says "demo", and every embedder must know a rename trick
(`larry = { package = "lgwks_larry", ... }`) to write one import. moo embeds Larry
through `embed::run` (ADR 0241), the door of the Copilot answer (#423, Track 2); the
first thing its author reads is the import name, and it should be the package's own.

## Frontier

Cargo's default names a library target after its package, and the crates people
embed keep that default: tokio's README adds `tokio = { version = ...,
features = ["full"] }` and imports `use tokio::net::TcpListener`; serde's and
ripgrep's `grep-*` crates document imports under their own package names
(`use serde::...`, `use grep_searcher::...`). An explicit `[lib] name` override is
the exception, and nothing in the default-import world writes one. Larry's override
made it the exception for no gain a consumer can feel.

## Decision

- The `[lib] name = "larry_demo"` override is removed: the library target is
  `lgwks_larry`, the package's default. A person who adds the package with no
  rename writes `lgwks_larry::embed`.
- Every binary, test and doc example imports the crate under its real name; the
  embedding guide and README show `lgwks_larry = { version = "0.0.5" }` with no
  rename.
- The self dev-dependency that turns the `fixture` feature on for the integration
  tests is keyed by the package's own name: `lgwks_larry = { path = ".", features =
  ["fixture"] }` (a renamed alias panics cargo-deny's krates 0.22). It is the one reason a test
  target compiles the library with `fixture` on, and a path-only self dev-dependency
  is dropped from the published manifest, so a shipped build still carries no owner
  double (larry#68).
- The published version stays 0.0.x until the Director names 1.0, so this import
  change lands inside the same major-version-zero line (SemVer 2.0.0 item 4).

## Consequences

- A consumer's manifest is `lgwks_larry = { version = "0.0.5" }` and its import is
  `lgwks_larry::embed`; no rename.
- Every in-repo path is renamed; a `larry_demo` string in src, tests, benches,
  README or the embedding guide fails `tests/release_manifest.rs`.
- The fixture feature reaches test targets only, through the self dev-dependency, and
  it never ships: a path-only self dev-dependency is dropped from the published manifest.
- A crate that already renames the package (`larry = { package = "lgwks_larry" }`)
  keeps building, because the package name did not move; the target name did,
  inside 0.0.x.
- ADR 0242's name argument is superseded in part: the package rename stands, the
  library-target override goes.

## Strategic fit

Larry is the Copilot answer (mission: Logic OS replaces Microsoft's whole stack by
2027-03-21; the work graph #423, Track 2). Its first consumer is moo, and the first
line moo writes is the import. A library whose import name matches its package name
is one fewer thing every embedder must learn, and it ends the last `larry_demo`
left in the source tree after the package rename (larry#884, ADR 0242).

## Rejected

- Keep `larry_demo` and the consumer rename (ADR 0242's original choice): the name
  says demo on production code, every embedder must learn a package rename to
  write one import, and README, the embedding guide and every doc example carry
  the trick forever.
- Keep the old alias name on the dev-dependency (`larry_demo = { package =
  "lgwks_larry", ... }`): it would leave the demo name in the manifest and read as
  a separate demo crate beside the renamed library.
- Drop the self dev-dependency: the `fixture` feature then never reaches the
  integration tests, which drive the scripted owner.

## What reverses it

A Director finding that the default import name is wrong for the estate (for
example a crates.io namespace conflict with `lgwks_*`), or a measured embedder cost
worse than the rename trick: restore `[lib] name` and the alias, and the manifest
test flips back with them. The code cost either way is one manifest line.

## Falsifiers

- `tests/release_manifest.rs`
  `the_library_target_is_the_package_name_and_no_source_says_the_old_demo_name`
  fails on main's source (`[lib] name = "larry_demo"`, the old name in 89 test
  files) and passes on the renamed tree.
- `tests/release_manifest.rs` `the_published_package_is_lgwks_larry_at_the_approved_version`
  reads `type_name::<lgwks_larry::embed::Outcome>` as `lgwks_larry::embed::`.
