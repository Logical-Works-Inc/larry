---
type: Design
title: Cargo sweep, what Larry builds on and where Loco fills the estate's gaps
description: Every Larry capability mapped to its estate owner, a forge port or Loco.rs, with cargo measurements, the order to production and the benchmark against other harnesses.
resource: /docs/dependencies/cargo-sweep.md
tags: [larry, dependencies, loco, cargo, benchmarks, nine-axes]
generated: {by: claude-code, at: 2026-11-03}
verified: {by: claude-code, method: `larry governance` printed `PASS: document structure and governance inventory` and `cargo nextest run -E 'test(/governance|ship|toolchain|readme/)'` passed 209 of 209, 2026-12-15}
status: active
stale_after: 2026-12-03
sources:
  - https://loco.rs/docs/how-to/multi-tenancy
  - https://github.com/modelcontextprotocol/rust-sdk
  - https://arxiv.org/abs/2605.27922
  - https://arxiv.org/html/2601.11868v1
  - https://www.tbench.ai/leaderboard/terminal-bench/2.0
---

# Cargo sweep

Read 2026-11-26. Rule (Director 2026-10-24, 2026-11-03): estate first (`std`, `lgwks_std`, `lgwks_runtime`,
`lgwks_ast`, `lgwks_deps` at newest release: 8.3.0, 0.3.0, 7.0.0, 9.4.0 (larry#1087); Loco.rs where the estate
owns nothing; any other crate only with a `gap` issue on its manifest line. Labels: MEASURED, READ, DOC.

## Measured with cargo (MEASURED, stable toolchain, load average 4 to 6)

The measured table and its method moved to [the dependency root page](/docs/dependencies/README.md#cargo-sweep-measurements).

## The boundary, one row per capability

The owner table and gap issues moved to [the adapter manifest](/docs/dependencies/ADAPTER-MANIFEST.md#capability-boundary).

## Where Loco is used, and where it is refused

- `lgwks_runtime::app` serves (ADR 0021). Loco, where it lands, mails and keeps operational tables; it never
  serves routes, dispatches an effect, authorizes or holds authority.
- Every Loco table is a projection the journal rebuilds; dropping the database loses nothing but caches.
- One SQLite engine per binary: the executor ledger (larry#85, ADR 0004) takes `lgwks_deps/sqlite`, and Loco's
  `db-sqlite` links the same `libsqlite3-sys` 0.40 (measured 2026-11-24), so both share one engine (ADR 0104).
- Historical ADR 0021 measured `larry serve` at 45.97 s on the old 8.0.1 tree. The current shipped-pin measurement
  is recorded in [the measurements page](/docs/dependencies/README.md#cargo-sweep-measurements). Loco, when #91
  adds it, sits behind a feature with the `opt-level 0` override: `mailer` alone is +150 crates on the default
  build (ADR 0104).
- The production config boots in the live test (empty templated YAML becomes null and 500s a route).

## Forge: code once

`srinji-kaggss/forge-harness` already has a provider client, an MCP JSON-RPC server, worktree containment,
approvals and an audit chain. They move onto the estate (larry#71) rather than being rewritten. Parts that
`forge-mcp`'s NOTICE marks as adapted from OpenAI Codex are not ported; they are rewritten from the spec.

## Speed to production

1. larry#68 rows 1 to 5 (shipped): clock, the journal on `RecordJournal` (kill -9 loses nothing), fence, gate, retry.
2. Track 3 executor (larry#71): Director's own code daily, no customer data, no web layer, so no Loco cost.
3. Track 2 gateway (larry#70): `larry serve` on the app edge over the same runtime, two tenants, receipts.
4. Benchmarks (larry#72, larry#65) run on what shipped.

## Benchmarks against other harnesses (DOC until run)

Harness-Bench (106 tasks, harness crossed with model; compares Claude Code, Codex, OpenCode, OpenClaw,
Hermes, Goose, Nanobot) and Terminal-Bench 2.0 through Harbor (runs Claude Code, Codex CLI, OpenHands).
Model held constant, harness the only variable. Reported: pass rate, cost per accepted task,
p50/p95/p99, peak RSS, approvals seen, and receipt completeness, which only Larry can score. Built against a
seeded mock model endpoint first; scored runs need model spend (larry#72).

The nine axes this sweep is judged on are in [its axes page](/docs/dependencies/cargo-sweep-axes.md).
