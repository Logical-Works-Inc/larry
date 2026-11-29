---
type: ADR
title: "ADR 0227: a keyed body runs once"
description: Why a keyed run keeps its report before it removes its journal and reads every answer under its run lock.
resource: /docs/adr/0227-a-keyed-body-runs-once.md
tags: [larry, adr, executor, idempotency, journal]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: both journeys red on the source of main then green; 150 executor tests and clippy on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#834, larry#182, larry#90]
---

# 0227: a keyed body runs once

Status: accepted, 2026-11-29 (larry#834).

## Context

The gate removed a run's journal before the sealed report was kept. A kill or a full disk between
the two left a held row and no journal, and the next retry of that key ran the commands again. A
retry that claimed before the first run ended could also open a fresh journal after it.

## Decision

- The gate keeps a keyed run's report before it removes the journal. A report the store refuses
  keeps the journal, so the retry answers from it.
- The run lock is taken first. The kept report and the recovery evidence are read under it.
- A keyed run that does not hold the lock is `ExecError::StillRunning`.
- A lock won on a file its holder has removed is not held (device and inode are compared).

## Consequences

- MEASURED on the Oracle box, one run each, 32 retries: keyed first run 56.9 ms before and 46.8 ms
  after, retry p50 9.6 and 4.3 ms, p99 12.9 and 5.1 ms. The box was loaded, so no speed claim.
- A retry beside a live run was already refused, as a journal lock error. It is now one typed line.
- A run that fails with a typed error still seals nothing and gives its row back, as before.
- Reverse when the report and the journal are one durable record.

## Rejected

- One transaction over journal and report: the journal is a file of `lgwks_bot`, not a row.
- Keeping every journal: disk grows without bound and each start would recover finished runs.

## Falsifiers

- `tests/executor_idempotency_journey.rs`
  (`a_report_the_store_refuses_never_runs_the_command_again`,
  `a_keyed_retry_beside_a_live_run_is_refused_as_still_running`).
- `executor::gate::sim_steps::sim_a_keyed_body_runs_once_whatever_the_store_refuses`.
- `executor::recovery::sim::sim_a_lock_won_on_a_removed_file_is_not_held`.
