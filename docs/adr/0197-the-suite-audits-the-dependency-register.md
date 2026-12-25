---
type: ADR
title: The suite audits the dependency register with its own checker
description: A test calls lgwks_deps::check_dependencies, so a manifest edge and its approval cannot drift apart unseen.
resource: /docs/adr/0197-the-suite-audits-the-dependency-register.md
tags: [larry, adr, dependencies, supply-chain]
generated: {by: claude-code, at: 2026-11-29}
verified: none
reviewed: {by: claude-code, method: the test and lgwks-deps check run before and after, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [tests/deps_register.rs, contract/APPROVED.toml, Cargo.toml]
---

# ADR 0197: the suite audits the dependency register

## Status

Accepted, 2026-11-29 (larry#766). The `OR` list gives way when logicalworks-crates#1181 lands.

## Context

`lgwks-deps check .` ran by hand and not in CI. On main it refused 7 lines: one dev edge with no
approved kind, one licence the register no longer matched, four approvals with no retire table, and
two licence findings the checker raises itself. It refuses `ISC` in `Apache-2.0 OR ISC OR MIT` and
`LLVM-exception` in rustix's expression, although each offers `MIT` alone (SPDX 2.3.1 Annex D.4.2).

## Decision

- `tests/deps_register.rs` calls `lgwks_deps::check_dependencies`, the library the command runs.
  Any refusal fails the suite, except the one rename gap below.
- It names two exceptions by crate and identifier: the findings of logicalworks-crates#1181. A
  register licence that differs from the declared one is never excepted.
- It leaves out an expired review date. That verdict changes with the day, so the command judges it.
- Until `lgwks_deps` publishes the estate list that names `lgwks_runtime` (logicalworks-crates#1390,
  fixed on main by 241bfe36), the test excepts one `UnregisteredEdge` for the registry
  `lgwks_runtime =0.3.0` edge; no approval row can admit an estate crate. Remove it when that ships.
- The accepted licences stay `MIT, Apache-2.0`.
- Each approval has a retire table. Its cost is one edge built alone against an empty crate.
- `retire.replacement` names a `std` path as a stand-in, because the check admits no estate path
  from this repository (logicalworks-crates#1153). `blocker` names the real owner.

## Rejected

- Accept `ISC` and `LLVM-exception`: it admits a crate that offers nothing else.
- A test with its own reading of `APPROVED.toml`: a second checker drifts from the first.
- A new CI lane: the nextest lane already runs every test.

## Measured

Oracle, aarch64, 4 cores, load 8.7 to 10.1 (shared, not idle), rustc 1.100.0, no compiler cache.
Medians of 3 alternated cold `cargo build --locked` runs:

| edge | empty crate | with the edge | added | packages | rlib bytes added |
| --- | --- | --- | --- | --- | --- |
| crossterm | 0.31 s | 11.32 s | 11.01 s | 19 | 21,900,372 |
| unicode-width | 0.25 s | 0.59 s | 0.34 s | 1 | 210,962 |
| rustix | 0.29 s | 4.19 s | 3.90 s | 3 | 10,016,454 |
| rustls | 0.27 s | 19.18 s | 18.91 s | 14 | 55,432,026 |

Packages are the closure of the edge alone. Larry's lock already holds rustix and rustls through
`lgwks_std`, so each adds no package here. The test takes 0.55 s with Cargo's registry present.

## Consequences

- A dependency change without its register row now fails the suite.
- `lgwks-deps check .` stays refused on the 2 lines of logicalworks-crates#1181.
- When the checker reads `OR`, the test fails on the 2 listed lines. Remove them then.
- Reverse this decision when the CI lane runs the command itself and exits 0.
