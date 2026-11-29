---
type: ADR
title: "ADR 0195: a finished run leaves a memory journal"
description: Why a full run table retires finished runs, what is kept of each and why a journal file keeps its history.
resource: /docs/adr/0195-a-finished-run-leaves-a-memory-journal.md
tags: [larry, adr, runtime, journal, projection, capacity]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: seven new sims red on main's source then green; 932 runtime and contracts tests on the build box after merging main, 2026-11-29}
status: accepted
stale_after: 2027-05-28
sources: [larry#755, larry#489, larry#475, E35]
---

# 0195: a finished run leaves a memory journal

Status: accepted, 2026-11-28 (larry#755, part 1 of larry#489).

## Context

The projection never let a run view go and the journal kept every entry. A runtime ran at most
`run_capacity` runs in its whole life: finished runs held the table for good.

## Decision

- A tick that starts with a full run table retires every run that can never act again: terminal, or
  `Draft` with no question, with no command pending and every reserved effect reconciled.
- Its entries leave a memory journal and its view leaves the projection.
- The journal keeps its tenant, last state, command ids, operations and spend. `run_state` and
  `run_tenant` still answer it. A replay, a reuse or a foreign tenant is refused typed.
- A consumer's cursor chain starts from the count of facts that left its tenant, so a retirement
  makes an older cursor `StaleCursor` and no fact is skipped.
- Open work is never retired. A table full of open work still refuses the next run.
- A journal file keeps its history.

## Consequences

- MEASURED on the Toronto build box, test profile, 16 tenants, a table of 64: 100,000 runs end with no
  refusal and the journal holds at most 704 entries. Main's source refuses run 65.
- MEASURED in the same run: resident set 9,928 KiB at 10,000 runs and 39,452 KiB at 100,000, about
  336 bytes for each retired run. What is kept has no bound yet. larry#489 stays open for it, for a
  byte ceiling, for retirement before the entry ceiling and for a journal file.
- The executor uses a journal file for each task, so its history does not change.
- Reverse if a host needs a retired run's receipts. Keep them in the sealed record and measure the
  bytes for each run.

## Rejected

- Evict only the projection view: the journal keeps every entry, so memory and the entry ceiling
  still cap the runtime's life.
- Retire as soon as a run ends: a host reads a finished run's receipt while the table has room, and
  each retirement rebuilds the projection.
- Rewrite a journal file here: its framing and chain are `lgwks_bot`'s (ADR 0023), so compaction
  belongs to that owner.

## Falsifiers

- `crates/larry-runtime/tests/sim_runtime_lifetime.rs`
  (`sim_a_hundred_thousand_sequential_runs_on_one_runtime`,
  `sim_a_restore_after_a_retirement_keeps_what_retired_runs_answer`,
  `sim_a_retirement_never_skips_or_renumbers_a_consumers_facts`).
