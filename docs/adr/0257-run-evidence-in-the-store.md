---
type: ADR
title: A dead run's evidence is a row of the store
description: Recovered and refused run evidence moves from journals/<task>.recovered files into executor.db, under the tenant's row, byte and day quota, read by key.
resource: /docs/adr/0257-run-evidence-in-the-store.md
tags: [larry, adr, executor, recovery, quota]
generated: {by: claude-code, at: 2026-12-07}
verified: {by: claude-code, method: a million-run simulation and keyed journeys on the Toronto build box, 2026-12-07}
status: accepted
stale_after: 2027-01-07
sources: [src/executor/recovery.rs, src/executor/ledger/evidence.rs, src/executor/rlimit.rs, larry#502, larry#781]
---

# ADR 0257: run evidence lives in the store

## Status

Accepted by the Director, 2026-12-08 (larry#502).
Approved-By: AskUserQuestion d47124da-eb64-4dab-8432-2ff044a424eb/toolu_01GMh3Qe1dFbHPTmokNac5be
Director answer: "Accept (Recommended)"

## Context

A killed executor leaves `journals/<task>.journal`. The next start replays, restores and ticks it,
then renamed it to `<task>.recovered`, or `<task>.refused` when its bytes were refused, and a keyed
retry was answered from that file's bare existence (ADR 0037, larry#394). Nothing ever removed those
files: a host whose keyed runs keep dying collected one for each, forever (CWE-770). Every start
listed the whole directory, and every retry stat'ed it. Kept reports had already moved into
`executor.db` under a tenant quota (larry#781, ADR 0208); the evidence was the last state kept as
files beside the store.

## Decision

- Recovered and refused evidence is one row of `run_evidence` in `executor.db`, keyed by the run's
  id: its tenant, what the recovery made of it, the journal's bytes whole, and when it was recorded.
- The sweep writes the rows of one start's window in one immediate transaction and removes each
  journal only after that commit returns. A kill between the two leaves both the row and the journal;
  the next start finds the row, writes nothing (the first evidence of an id stands), and removes the
  file. A journal that cannot be removed stays and is retried.
- A retry and a restore read the evidence by key: `SELECT kind … WHERE task_id = ?`. Neither lists
  the journals directory for evidence, and the retry path stats no file.
- The liveness proof is unchanged: a run holds its `<task>.lock` for its whole life, and a journal's
  own lock is probed before it is read. Only the evidence moved.
- Three entries of the tenant's limits row (ADR 0181) bound it, as the report quota does:
  `evidence_rows` (100,000), `evidence_mib` (4,096) and `evidence_days` (30). `larry limits
  name=value` sets them.
- Past a quota the oldest rows leave first, in the order they were recorded, until the tenant's
  tally fits. A window whose own rows exceed the quota keeps the newest of them.
- A row that named no tenant, and a file an earlier build left, answers whichever retry derives the
  id: the id is already a function of the tenant (ADR 0229), so another tenant's run cannot derive
  it. The first start after the upgrade reads each `<task>.recovered` and `<task>.refused` file into
  the store once and removes it.
- The idempotency window is the newest `evidence_rows` rows and `evidence_mib` bytes of the tenant,
  each at most `evidence_days` old. Within it a retry of a dead run is answered as unknown and runs
  nothing; past it the evidence is gone and the retry runs the body again, as a report past
  `report_days` already does.

## Rejected

- Pruning the files by count and age: two stores of one fact that drift, a stat per retry, and a
  directory listing per start, which is the defect itself with a bound on it.
- An index table pointing at the files: the bytes still accumulate on disk, so the bound would be a
  second thing to keep true.
- Refusing evidence at the quota and leaving the journal: the journals directory grows again, and a
  kept journal starves the next start's window (larry#866).
- Deleting evidence before its run could be retried: the first start after a kill is the one most
  likely to be retried, so the newest row must be the last to leave, not the first.

## Consequences

- A state directory holds one file per live run and its lock, never one per dead run. MEASURED: a
  million keyed runs, one in 128 seeded dead (7,730: 3,827 recovered, 3,903 refused), left
  0 entries in `journals/` after (7,730 on the code before, one file per dead run), the store at
  1,241,088 bytes under its 100,000-row quota, the simulation in 1.2 s on the Toronto build box.
- A retry within the window is answered from the store in one indexed read; past it the body runs
  again, which the ADR states rather than hides.
- The store is bounded by the tenants a state directory serves times their quota, the bound kept
  reports already have (65,536 tenant keys at most).
- The upgrade of a state directory with old evidence files is one transaction per start, and the
  files are gone after the first.

## Reverse when

Logical-DB owns tenant state and quotas (AGENTS.md, one owner per capability): move the rows there
and keep the write-before-remove order and the by-key read.

## Proof

`executor::recovery::sim::evidence` (`sim_one_million_keyed_runs_keep_db_and_state_dir_bounded`,
`sim_the_evidence_rows_expire_with_the_tenants_window`,
`sim_the_evidence_byte_quota_drops_the_oldest_first`,
`sim_an_over_quota_evidence_row_is_still_kept_when_newest`,
`sim_another_tenant_never_reads_or_evicts_evidence`,
`sim_the_first_evidence_of_a_run_stands_for_every_later_recovery`,
`sim_each_evidence_file_is_read_into_the_store_once_and_removed`,
`sim_the_evidence_window_is_full_exactly_at_its_byte_bound`,
`sim_a_flushed_window_sets_aside_a_gone_journal_and_keeps_its_evidence`,
`sim_adopting_skips_a_file_that_is_no_evidence_and_takes_the_next`,
`sim_an_evidence_file_that_cannot_be_removed_stays_for_the_next_start`);
`executor::ledger::sim::sim_a_store_at_the_recovery_attempts_step_gains_the_evidence_table`;
`tests/executor_idempotency_journey.rs`
(`a_keyed_retry_after_a_recovery_fault_runs_nothing_and_keeps_the_journal`,
`a_killed_run_with_a_key_answers_from_its_recovered_journal_and_runs_nothing`,
`run_id::a_retry_across_the_upgrade_is_answered_from_what_the_earlier_build_kept`).
