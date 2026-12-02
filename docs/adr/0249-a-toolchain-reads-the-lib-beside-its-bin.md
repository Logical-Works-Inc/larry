---
type: ADR
title: "ADR 0249: A toolchain reads the lib beside its bin"
description: Why a confined command reads the lib directory beside each PATH bin directory.
resource: /docs/adr/0249-a-toolchain-reads-the-lib-beside-its-bin.md
tags: [larry, adr, executor, confine, landlock, seatbelt]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: sim_confine_a_toolchain_reads_the_lib_beside_its_bin red on main (Operation not permitted) and green after, 2026-12-02}
status: accepted
stale_after: 2027-06-02
sources: [larry#905, larry#498, ADR 0182, ld.so(8)]
---

# 0249: A toolchain reads the lib beside its bin

Status: accepted, 2026-12-02 (larry#905).
Approved-By: AskUserQuestion e804ce48-7229-436c-af70-29b1b3a98d7b/toolu_01RkV9irWgDticrx1v9USaEA
Director answer: "Accept (Recommended)"

## Context

A confined command reads the system, each `PATH` directory and its workspace copy (larry#498,
ADR 0182). A toolchain keeps its shared libraries in `<prefix>/lib` beside the `<prefix>/bin` on
`PATH`. rustup's `rustc` loads `librustc_driver-*.so` through its RUNPATH `$ORIGIN/../lib`, so the
loader was refused and no confined command could build or test Rust. In the benchmark of
2026-12-02 (82 polyglot tasks), 3 of Larry's Rust failures said so, and its 21 Rust passes were
written without one test run.

## Decision

- Each `PATH` directory named `bin` also grants read-only access to the `lib` beside it.
- The same guards hold: never the home directory or a directory that holds it, never the state
  directory or anything beneath or above it, resolved through links, within the same root bound.
- One root list serves Landlock and Seatbelt, so both platforms change together.

## Consequences

- rustup, nvm and `/usr/local` toolchains load their libraries inside the confinement.
- Rejected: granting each `PATH` directory's parent prefix. It is too broad: `~/.cargo` holds
  registry credentials.
- Rejected: a hard-coded list of toolchain library paths. It breaks on every new layout.
- A measurement that would reverse this: a sibling `lib` shown to hold a secret.
