---
type: ADR
title: "ADR 0253: Larry ships on crates.io as one crate"
description: The runtime and the contracts are modules of lgwks_larry, so a release publishes one package.
resource: /docs/adr/0253-larry-ships-as-one-crate.md
tags: [larry, adr, release, packaging]
generated: {by: claude-code, at: 2026-12-05}
verified: {by: claude-code, method: the Director's AskUserQuestion answer and tests/release_manifest.rs, 2026-12-05}
status: accepted
stale_after: 2027-06-05
sources: [larry#917, larry#884, ADR 0242, larry#872]
---

# 0253: Larry ships on crates.io as one crate

Status: accepted, 2026-12-05 (larry#917). Supersedes the package list of ADR 0242.

Approved-By: AskUserQuestion a62e739e-1df0-43cb-9273-244bc5c8aa4f/toolu_01RbWKGtf9sait74uotyPmKk
Director answer: "1 RUNTIME 1 CRATE. STOP THIS BS"

## Context

ADR 0242 published three packages in lockstep: `lgwks_larry`, `lgwks_larry_runtime` and
`lgwks_larry_contracts`. The Director, 2026-12-02: "WHY THE FUCK R 3 CRATES PUBLISHED? THERE IS
ONLY 1 FUCKING CRATE"; asked again for 0.0.5, 2026-12-05: "1 RUNTIME 1 CRATE".

## Decision

- One package, `lgwks_larry`. `crates/larry-runtime` is the module `larry::runtime` and
  `crates/larry-contracts` is `larry::contracts`. The runtime's inner `runtime` module is folded
  into `larry::runtime`, so `Runtime` and `RuntimeSettings` sit one level up.
- The contracts' `serde` feature is gone: the one crate always carries JSON. The runtime's
  `fixture` feature is a feature of `lgwks_larry`; the integration tests turn it on through a
  path dev-dependency on the crate itself, which crates.io drops.
- Their tests move to `tests/`. A match over a contract enum is exhaustive now: inside one crate
  `#[non_exhaustive]` asks no wildcard, so a new variant fails to compile at every match.
- `lgwks_larry_runtime` and `lgwks_larry_contracts` stay frozen at 0.0.4 on crates.io.

## Consequences

- An embedder writes `larry::runtime::journal::Journal`, not `lgwks_larry_runtime::journal::Journal`.
- Cold build and test link time fall: one crate, no second and third library to compile.

## Rejected

- Three packages in lockstep: the Director refused it twice.

## Falsifiers

- `tests/release_manifest.rs` `the_runtime_and_the_contracts_ship_inside_the_one_crate`.
- Reverses if a consumer needs the runtime without the executor, or the cold build passes 60 s.
