---
type: Evidence
title: C01 exact adapter, API and source-license manifest
description: Sibling reuse contracts, license audit, ecosystem protocol boundaries, E57 obligations and runtime consumption recorded for Larry work package C01.
resource: /docs/dependencies/ADAPTER-MANIFEST.md
tags: [larry, adapters, licenses, dependencies, evidence, c01]
generated: {by: opencode, at: 2026-09-16}
updated: {by: agent:claude-code, at: 2026-09-18, note: one-repo consolidation corrected the consumption section}
verified: none
reviewed: {by: opencode, method: read sibling and lgwks Cargo.toml license fields, contract/APPROVED.toml and pinned-revision presence checks, ledger receipts and specification Cell 11 allocation lines; no integration executed}
status: active
stale_after: 2026-10-18
sources: [/specification.md, /research-ledger.md, /docs/dependencies/README.md, sibling Cargo.toml manifests read 2026-09-16, contract/APPROVED.toml read 2026-09-18, `lgwks-deps check .` run 2026-09-18]
---

# C01 adapter/API/source-license manifest

## Parts

1. [Purpose and authority](/docs/dependencies/adapter-manifest/01-purpose-and-authority.md)
2. [In-workspace consumption](/docs/dependencies/adapter-manifest/02-in-workspace-consumption.md)

## Capability boundary

| Larry needs | Owner | Rejected alternative, and why |
|---|---|---|
| Async runtime, net, supervision | `lgwks_runtime::rt` | `tokio::main`: one process driver, `lgwks_runtime::block_on` |
| Tick clock, authority expiry (larry#74) | `lgwks_runtime::clock`, `skew`, defaults off: 22 to 27 crates, cold 4.2 s to 6.4 s | the deleted `larry-runtime` clock |
| Journal, crash recovery, replay (larry#75) | `lgwks_runtime::kernel::journal::RecordJournal`, group-committed (ADR 0023) | Loco jobs or SeaORM rows: a second journal |
| Dispatch fence, offline exposure (larry#76, #99) | `lgwks_runtime::broker` (ADR 0024, 0026) | the `larry-runtime` revocation fence |
| Tick, projection | `lgwks_runtime` ECS world | Loco scheduler: not deterministic, not replayable |
| Authority, grants (larry#77) | `lgwks_runtime::gate` `GrantSet`, `cap::Auth`; policy from secure-authority | the `BTreeSet` coverage loops in `larry-contracts`; Loco `auth`: it authenticates, it never authorizes |
| Effect keys, retry, dispatch certainty (larry#78) | `lgwks_runtime::effect`, `retry`, defaults off: no new crate | the inline attempt counter in `larry-runtime` (larry#68) |
| Receipts signed (larry#86, ADR 0006) | `lgwks_std::sign` (ed25519), seed in `lgwks_deps` `sqlite` | forge's SipHash audit chain: a MAC, no offline check |
| Sealed records at rest | `lgwks_runtime::sealed` | none needed |
| Model client on the tenant route table (ADR 0039) | `lgwks_std::http` + `json` + `retry`, ported from forge-providers | `async-openai`: a second client, more crates |
| Code reading, diffs | `lgwks_ast`, whose checked parse now judges the temp-path rule (ADR 0058) | `syn`: the estate has one reader |
| Prompt-injection screen (larry#37) | `lgwks_deps` `llm-guard` | a classifier of our own first |
| Rerank port (larry#53) | `lgwks_deps` `ml-candle`, `ml-tokenizers` | Python reranker: banned |
| Terminal UI (larry#239, ADR 0045) | Larry's own cell frame on `crossterm` =0.29.0 (`windows` for its console backend, compiled there alone, larry#962) and `unicode-width` =0.2.3, gap crates#1067 | AppCUI: bold lost its colour, 82 crates; cursive, iocraft, ratatui: see ADR 0045 |
| HTTP routes, body, tenant bounds, TLS (larry#88, #505) | `lgwks_runtime::app` (axum via `lgwks_deps`), ADR 0021; TLS is `App::serve_tls` (`lgwks_runtime` `tls`, crates#1042, ADR 0107), replacing Larry's front and `rustls` (larry#930, ADR 0264) | Loco: +135 crates at defaults off (1.3.1), a second edge; a TLS proxy leaves the bearer key clear |
| Human sign-in, password hashing, magic links | **planned (#89)**: Loco `auth` | estate owns none yet |
| Approval mail, out-of-band checks (larry#41) | **planned (#91)**: Loco mailers (lettre) | estate owns none yet |
| Side jobs (mail fan-out, digests) | **planned (#91)**: Loco workers | effects: never, they stay on the journal |
| Operational tables, migrations | **planned (#90)**: Loco SeaORM, rebuilt from the journal | authority in SQL: refused |
| Config, env, CLI tasks | **planned (#70)**: Loco | estate owns none yet |
| Row-level tenancy | **planned (#89)**: Loco `multi-tenancy`, Postgres RLS backstop | developer discipline alone |
| MCP stdio (Face 3) | forge-mcp server ported onto `lgwks_std::json` | `rmcp`: 62 crates for JSON-RPC we own |
| MCP remote, Streamable HTTP and OAuth (Face 2) | `rmcp` | stdio port: carries no transport or OAuth |
| Sandboxed execution | Nova (crates#846); code mode (a program the model wrote, larry#828, ADR 0232): `wasmi` over the pinned quickjs-ng module and `ruzstd`, gap crates#1183, +10 crates, | forge stations: interim, Apple `container` only; for code mode `rquickjs` (its interrupt misses long built-ins), `boa_engine` (memory growth aborts), |
|  | cold +45.3 s and +2.3 s | `wasmtime` (111 crates, 1.8 s start) |
| Terminal commands, interim kernel confinement (larry#243, ADR 0046) | host `sandbox-exec` (macOS), `setpriv --landlock` (Linux), gap crates#1075 | host-wide `model.command`: refused |
| Executor process groups, orphan reaping (larry#85) | `lgwks_std::process` | processkit: kill-on-drop dies with its owner under kill -9 |
| Workspace directory mode reset before removal (larry#334, #366) | `lgwks_std::fs::capability::Dir` holds the walk; `rustix` =1.1.6 `openat`/`chmodat` until the estate adds a mode-reset call, gap crates#1113 | `std::fs::set_permissions` by path: follows a link swapped in after the check (CWE-367, CWE-59) |
| Executor ledger of live groups (larry#85); answers of retired runs in `larry-runtime` (larry#786, ADR 0220: that crate goes from 41 to 47 crates, cold build 289.8 s to 303.7 s, | `lgwks_deps` `sqlite` | a pid file: no start instant, so a reused pid reads as live; answers in memory: grow with every run; |
| median of 3, Oracle, load 9 to 14) |  | `RecordJournal::continue_with`: keeps every superseded file (crates#1180) |
| Store connections reused per store (larry#910) | `parking_lot` =0.12.5 owned guard, gap crates#1212, +0 crates (in the lock through tokio); 10,000 submits p50 18.7 to 5.8 ms, wall 14.4 to 4.7 s | a connection per open: the schema parse is half of each request |
| Typed errors | the estate's `lgwks_macros::Error` derive (`Display`, `Error`, `From`; a `#[from]` or `#[source]` field is the source, lgwks_ast 6.1.2 `error_derive/parse.rs`), on every error type since larry#435; | `thiserror` (removed larry#339: its gap #842 closed) |
|  | `RouteError`, `RerankError` (an `Option` source) and `mutants::Fault` (a source inside a non-`Error` field) keep hand-written impls |  |
| Memory, durable product state | Logical-DB | any substitute store: refused |

Gap issues (logicalworks-crates): #848 web layer; #849 SQLite lane; #850 remote MCP; #846 Nova; #1113 mode
reset from a held `Dir`; #1141 durable file replace; #1143 process-group exit wait. Each manifest line cites one.

Moved from [the cargo sweep](/docs/dependencies/cargo-sweep.md) word for word (larry#1036).
