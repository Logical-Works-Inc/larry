---
type: ADR
title: "ADR 0247: The recovery window is ordered by recorded attempts"
description: Why a start recovers the journals tried fewest times first, with the counts in the executor ledger.
resource: /docs/adr/0247-the-recovery-window-is-ordered-by-recorded-attempts.md
tags: [larry, adr, executor, recovery, ledger]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: executor::recovery::sim::window red on main and green after; 271 recovery, ledger and executor tests on Oracle, 2026-12-02}
status: accepted
stale_after: 2027-06-02
sources: [larry#866, larry#860, larry#394, larry#591, ADR 0094, ADR 0149, ADR 0230]
---

# 0247: The recovery window is ordered by recorded attempts

Status: accepted, 2026-12-02 (larry#866, part of larry#860).

## Context

A start recovers at most 1024 task journals. They were taken in name order, and a journal the
recovery keeps for a passing fault (a device fault, an unopenable run lock) stays
`<task>.journal`. So 1024 journals that keep failing took the same first places on every
start, no later leftover was ever recovered, and their reservations never settled as
`OutcomeUnknown`.

## Decision

- The executor ledger holds `recovery_attempts(task_id, attempts)`, migration step 23.
- A sweep orders the journals by recorded attempts, a journal with no row first, then by name,
  and then takes the first 1024. Each journal it keeps counts one more attempt. A task whose
  journal is gone (set aside, or settled by a keyed retry) loses its row in the same
  transaction.
- A kept journal keeps its name, so a keyed retry and the workspace liveness probe read it as
  before.

## Consequences

- A fresh leftover is in the next start's window whatever the kept journals are called, and
  the kept ones take turns: any two starts in a row try every one of 1,025.
- The table holds at most one row per journal still on disk.

## Rejected

- Renaming a kept journal to a parked name: a keyed retry and the liveness probe read only
  `<task>.journal`, so each needs an unpark and its own race analysis, and ordering parked
  files by mtime or ctime ties at Linux's coarse file clock. Reversed if the ledger becomes
  unavailable at the sweep.
