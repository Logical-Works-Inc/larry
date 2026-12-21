---
type: Design
title: Larry dependency root and sibling order
description: Logicalworks-Crates is the core starting point for dependencies; estate siblings follow through narrow adapters with pinned revisions.
resource: /docs/dependencies/README.md
tags: [larry, dependencies, logicalworks-crates, adapters]
generated: {by: opencode, at: 2026-09-16}
verified: none
reviewed: {by: opencode, method: Director decision 2026-09-16 and ledger revision pins; no integration executed}
status: final-structure-v1.1
stale_after: 2026-10-16
sources: [Director conversation 2026-09-16, /research-ledger.md, /specification.md]
---

# Dependency root: Logicalworks-Crates

**Director-settled 2026-09-16: Logicalworks-Crates is the core starting
point for dependencies.** Every Larry dependency chain begins there; no
component, adapter or tool may root its dependency graph elsewhere. This
settles the starting point; it does not by itself ratify D21's reuse
mechanics or claim any sibling is production-ready from its name (D21).

## Foundation surfaces

`std`, `lgwks_std`, `lgwks_runtime`, `lgwks_deps`, with `lgwks_ast` as the
existing parser. Third-party dependencies enter only through the estate's
admission/storefront process; no copied vendor trees and no dual engines.

The capability-by-capability map (estate owner, forge port or Loco.rs), with
cargo measurements, is [the cargo sweep](/docs/dependencies/cargo-sweep.md)
(2026-11-03); where it and this page differ, the sweep is newer.

## Sibling adapter order

| Order | Owner | Larry consumes | Ledger-pinned inspection revision |
|---|---|---|---|
| 1 | Logicalworks-Crates | std/bot/deps foundation, lgwks_ast parser | `30ae69deca86eb25c95e113296eb2d08f50526a7` |
| 2 | Logical-DB | durable records, sync, restore; memory persistence | `e4e1ead86042cc917e959c3f5fb2206ff61f9319` |
| 3 | Secure-Authority | capability issue/verify (Biscuit, TTL ceiling) | `ab417c9f8f664271cf5966e24c51bdc337aa4bed` |
| 4 | Nova | compute leases, isolation profiles | `34fd34aa757c4d4fce941beb92cc297f075be80c` |
| 5 | Moo | workspace claims, editor integration | `a4e64252368226913f92a1453c8b435bd1efbede` |
| 6 | Sentinel | egress, pinned fetch, search boundary | `a3d62f765352636a4f930d0ad3d1f222c13be9f7` |

Revisions identify inspected reference snapshots; they are not production
readiness claims and are re-pinned through C01 compatibility testing before
any integration. Missing sibling semantics are integration work in the
sibling owner, never a reason to duplicate them inside Larry.

## Gate

C01 owns the adapter/API/source-license manifest and conformance fixtures;
no implementation cell bypasses this dependency order, and the memory hold
(Logical-DB readiness) stays intact.

## File-specific excellence record

Requirement: one explicit dependency root with pinned reuse evidence.
Axes: decoupled, portable, multi-tenanted-by-default integration. Predicted
outcome: zero parallel authorities and zero vendored twins. Verification:
ledger anchors above, structural gate, C01 conformance fixtures when they
exist. Unresolved: sibling readiness proofs; all integration results NOT RUN.

## Cargo sweep measurements

Moved from [the cargo sweep](/docs/dependencies/cargo-sweep.md) word for word (larry#1036).

| Scratch set | Unique crates | Cold build | Peak RSS | Result |
|---|---|---|---|---|
| Larry's estate set + `loco-rs =1.3.1`, defaults off, 2026-11-24: none, `auth`, `mailer`, `worker`+`db-postgres`, `with-db`+`db-sqlite`, `with-db`+`db-postgres` | 209 to 344, 360, 359, 388, 416, 429 | not built | not built | resolves; `db-sqlite` and `lgwks_deps` `sqlite` share `libsqlite3-sys` 0.40, so crates#849's clash is gone (ADR 0104) |
| Larry's estate set less one edge, 2026-11-24: lgwks_bot `edge`, lgwks_ast `lang-rust`, `crossterm` | 141, 188, 197 | not built | not built | `edge` pulls the bevy ECS (crates#1138); `lang-rust` pulls ast-grep (crates#1139) |
| `rmcp =3.8.0` (`server`, `transport-io`), deps at `opt-level 3` | 62 | 69.5 s | 545 MB | resolves |
| Larry's estate set + `lgwks_bot =7.1.1` (`edge`, `script`), 2026-11-08; Larry ships on 8.2.0 | 220 (111 without) | 35.8 s (22.7 s) | 1.08 GB | resolves; `edge` alone compiles from 8.0.1 |
| Historical larry#88 branch on `lgwks_bot =8.0.1` (`edge`, `signal`), `cargo build --bins`, load 10.4, 2026-11-09 | 225 | 45.97 s | 998 MB | historical, not the shipped pin set |
| Larry's branch for larry#293 on `lgwks_ast =6.0.3` (`lang-rust`), `env -u CARGO_BUILD_BUILD_DIR cargo build --bins --locked --target-dir <fresh>`, 2026-11-17; | 228 (214 without) | 406.7 s, load 5.75 to 10.55 on 4 cores (73% CPU) | 598 MB | resolves; `larry governance`'s temp-path rule p50 279.5 ms, p95 282.8 ms, |
| the tree without the edge measured 230.8 s on 214 crates the same day |  |  |  | p99 356.1 ms per check over the root's `src` and `tests` (ADR 0061) |
| Larry shipped pins 5.0.0 / 10.0.3 / 6.1.1 / 8.0.0, fresh target on Toronto, 2026-11-26 | 217 | 124.94 s | 666.4 MiB (682,440 KiB) | resolves; `lgwks-box` cache enabled |
| Larry shipped pins 5.1.0 / 10.0.3 / 6.1.1 / 8.0.0 (larry#510, ADR 0170), fresh target on Toronto, 2026-11-28 | 217 | 515.95 s at load 27 on 8 cores, not comparable with the row above | 1,322 MiB (1,353,936 KiB) | resolves; the lock moves `lgwks_std` and `ureq` (3.5.2) and adds no crate |
| Larry pins 6.0.0 / 11.0.0 / 6.1.2 / 9.2.0 with TLS on the estate edge (larry#930, ADR 0264), fresh target on Oracle, 2026-12-08 | 185 (224 at 1789fd18, the drop is the third-party ECS) | 46.47 s; 65.08 s with the direct `rustls` edge still there, both at different loads, so the walls do not compare | 1,181,464 KiB | resolves; the direct `rustls` edge added no crate (ureq already pulled it) |

Method: `lgwks-box cargo tree --workspace --locked -e normal --prefix none | sort -u | wc -l` printed 217.
`lgwks-box sh -lc 'fresh=$(mktemp -d /tmp/larry-217-after.XXXXXX); /usr/bin/time -f "elapsed_seconds=%e peak_rss_kib=%M" cargo build --bins --locked --target-dir "$fresh"'`
printed `elapsed_seconds=124.94 peak_rss_kib=682440` on Toronto with the box cache enabled. Older rows are historical.
