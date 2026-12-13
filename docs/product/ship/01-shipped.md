---
type: Checklist
title: Larry ship checklist, Shipped
description: The Shipped lines of the ship checklist; each shipping PR ticks its own line.
resource: /docs/product/ship/01-shipped.md
tags: [larry, plan, checklist, ship]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: lines moved from docs/product/SHIP.md word for word, larry#871}
status: live
stale_after: 2026-12-16
sources: [/docs/product/SHIP.md, larry#871]
---
# Ship checklist: Shipped
## Shipped
- [x] #112 newest estate pins, #116 runner by visibility: PR #113, ea3645d. #117 public-alpha warning, SECURITY.md, CONTRIBUTING.md, licence clause: PR #118, 4ff17c5. #673 newest estate pin lgwks_std 5.1.0, every commit was refused on 5.0.0: the lock moves lgwks_std and ureq 3.5.1 to 3.5.2, no source change. #508 lgwks_std 5.2.0, whose `Client::post_stream_with` streams a session reply: PR #880.
- [x] #119 cancellation waits for reconciliation, runtime split: PR #120, 1f46189, 544 tests in 2.03 s. #121 `target/` ignored at any depth: PR #122, a65507a. Repository public 2026-11-06: runner deleted, interaction limits, fork-PR approval, private reporting.
- [x] #201 model routing 1: a route table per tenant replaces the hardcoded 9router gateway and model (ADR 0039): PR #222, 910 tests. #209 a retry after a refused sync is refused, and only a restore admits it (ADR 0036): PR #220. #206 a diff over 1 MiB seals unaccepted and verify agrees (ADR 0038):
  - PR #221. #518 a store holding more than 256 routes for a tenant is refused, never cut (ADR 0162): PR #670, 69 of 69 route tests on toronto, the journey exited 0 over 257 rows before. #671 a refused route command changes nothing: past the bound `price`, `add` and `default` refuse before they write, and a price the table refuses is not kept (ADR 0162):
  - PR #674, 363 of 363 focused tests on oracle, `route price` changed the store over 257 rows before.
- [x] #210 serve: plaintext bind needs LARRY_SERVE_PLAINTEXT=1, larry serve revoke, 65,536-key cap (ADR 0040): PR #223. #219 a reduce that fails after the journal took a command keeps it pending (ADR 0041): PR #225, 913 tests. #214 a surviving process group keeps its ledger row, every executor wait bounded (ADR 0042): PR #226,
  - spawn-to-row p99 14.25 ms. #590 a command the ledger cannot record is killed before its group is settled, so the drop never waits out the command (ADR 0141): PR #604, the old drop waited 30.0 s and failed, 35 of 35 group, run and ADR tests after. #591 an unopenable run lock reads as a live run, so the next start runs (ADR 0149): PR #625,
  - the journey exited 1 with `Is a directory` before, 61 of 61 recovery, ledger and leftover tests green on oracle after, 4 of 4 judged mutants killed. #645 a kill -9 between the spawn and the record runs nothing, because the command waits behind a gate until its row is written (ADR 0167): PR #661, the journey failed before,
  - 340 of 340 executor sims and 234 of 234 journeys green on oracle after, command run p50 11 to 12 ms before and 14 to 18 ms after. #728 `larry serve` binds loopback only and reads no plaintext opt-in (ADR 0188): PR #751, the journey failed on main's source, 99 of 99 serve, help, ADR and checklist tests pass on toronto. TLS (#505) followed in section 4.
- [x] #944 The mutation lane builds each shard once: the shard step compiles incrementally and a shard holds ten mutants (ADR 0266): PR #947, per-mutant build and test seconds in its body.
- [x] #945 CI builds the suite once, runs it once and skips rows whose inputs passed: the 122 integration targets are one binary, `simulation` and `e2e/journey` read the one JUnit report with `larry junit check`, and a record from main skips a row whose inputs passed (ADR 0265): PR #946, cold test compile 220 s to 78.6 s on 8 cores, 2,547 tests in 139.9 s on toronto.
