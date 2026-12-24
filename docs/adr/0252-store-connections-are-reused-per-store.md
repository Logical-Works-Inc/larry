---
type: ADR
title: "ADR 0252: Store connections are reused per store"
description: Why larry serve leases migrated executor.db connections from a shelf its door owns, through parking_lot's owned guard.
resource: /docs/adr/0252-store-connections-are-reused-per-store.md
tags: [larry, adr, executor, ledger, serve, performance, dependency]
generated: {by: claude-code, at: 2026-12-04}
verified: {by: claude-code, method: executor::ledger::sim::pool and submit::ten_thousand_submits_are_served_with_no_error on Oracle, 2026-12-04}
status: accepted
stale_after: 2027-06-04
sources: [larry#910, logicalworks-crates#1212, SQLite "The Schema Table", CWE-672, CWE-770]
---

# 0252: Store connections are reused per store

Status: accepted, 2026-12-04 (larry#910).
Approved-By: AskUserQuestion a62e739e-1df0-43cb-9273-244bc5c8aa4f/toolu_01PDfWRFoV9yjkrZhkBHQUM7
Director answer: "Accept and ship (Recommended)"

## Context

Every `larry serve` request opened `executor.db` two or more times. A new SQLite connection
parses the whole 23-step schema, and every allocation of that parse takes SQLite's global memory
mutex. MEASURED with perf on Oracle (4 cores): `Ledger::open` was 51.6% of the command thread,
`sqlite3Init` 38.5%, the malloc mutex and futex 20.9%, the close 13.8%. `lgwks_deps::sqlite` has
no pool (logicalworks-crates#1212), and `lgwks_bot::rt::sync` re-exports tokio's `Mutex` but not
its owned guard.

## Decision

- `Shelves` (`src/executor/ledger_pool.rs`) is a value its owner passes in. `larry serve`'s door
  holds one for the process and gives it to each request's `Settings`; `settings.ledger()` leases.
  A plain `Ledger::open` opens a new connection, as before.
- A lease is `parking_lot`'s owned guard (`arc_lock`, `send_guard`): dropping the ledger hands the
  connection back. Nothing waits: a busy shelf opens a new connection.
- Bounds: 32 connections per store, 16 stores, an idle store evicted. `migrate` reads the version
  on every lease; an open transaction is rolled back before reuse; a store made again at its path
  (device, inode, birth time) is never served by the old file's connection.
  A file written over in place keeps that identity; ADR 0269 refuses it.
- `parking_lot` =0.12.5 is already in the lock through tokio (+0 crates), cited to crates#1212.

## Consequences

- MEASURED, 10,000 submits, 3 runs each: p50 18.6-19.0 ms to 5.7-5.9 ms, p99 93-98 ms to 34-38 ms,
  wall 14.2-14.5 s to 4.6-4.8 s, peak RSS 58 MiB to 31 MiB, 0 errors before and after.
- Rejected: one `Ledger` held in `Settings` for the process; every call site takes the state
  directory, so it rewires 30 sites and still opens once per tenant directory. Rejected: a
  process-global shelf; the guard refuses process-global mutable state shared by every tenant.
  Rejected: tokio's `OwnedMutexGuard` through `lgwks_deps`; the estate routes tokio through
  `lgwks_bot::rt`, which does not export it.
- The edge retires when `lgwks_deps::sqlite` pools or `lgwks_bot::rt::sync` exports an owned guard.
- A measurement that would reverse this: a serve run whose p99 or peak RSS is worse with the shelf
  than without it at the same load.
