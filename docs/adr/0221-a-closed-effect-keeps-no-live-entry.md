---
type: ADR
title: "ADR 0221: a closed effect keeps no live entry"
description: Why an effect closed as succeeded, failed or compensated leaves the live table, and who then refuses its reused id.
resource: /docs/adr/0221-a-closed-effect-keeps-no-live-entry.md
tags: [larry, adr, runtime, restore, tick]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the sim red on the source of main then green; the runtime tests, clippy and the open-work bench on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#809, larry#490, larry#200]
---

# 0221: a closed effect keeps no live entry

Status: accepted, 2026-11-29 (larry#809, part of larry#490).

## Context

The live table held an entry, with an authority proof and the shown grant, for every effect the
journal reserved. A restore built one for each closed effect. Stage 3 walked them all on every tick.

## Decision

- An effect closed as succeeded, failed or compensated leaves the table when its receipt is recorded.
- A restore builds no entry and no proof for it.
- A permanent unknown keeps its entry: it is unresolved and holds a correction.
- A correction waits while its run has any entry.
- A reused operation id is asked of the fold, which holds every reserved id. No new set is kept.

## Consequences

- MEASURED on the SSD Nodes Toronto box, test profile, three alternated runs each, 60,000 closed
  effects: a tick that takes one submission has p50 95.6, 86.5 and 100.0 ms before and 0.50 ms in
  each run after. Peak RSS after the restore falls from 634,160 to 634,208 KiB to 534,716 to
  534,724 KiB.
- MEASURED, same runs: restore time is 4.4 to 6.1 s before and 4.2 to 5.2 s after. No claim.
- The journal and the fold still hold the history, so restore is still linear in it (larry#490).
- Reverse when a reader needs a closed effect's proof or grant. None does.

## Rejected

- An index of open operations beside the whole table: each closed effect's proof and grant stay
  resident and a restore still builds them.
- A set of closed operation ids: the fold already holds every reserved id.

## Falsifiers

- `runtime::admission::tests::sim_reduce::sim_a_closed_effect_keeps_no_live_entry`.
- `crates/larry-runtime/tests/open_work_cost.rs`
  (`open_work_benchmark_prints_all_required_percentiles`).
