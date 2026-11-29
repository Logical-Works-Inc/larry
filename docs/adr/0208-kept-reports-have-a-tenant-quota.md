---
type: ADR
title: A tenant's kept reports have a quota
description: Each kept report carries its tenant, and a tenant at its row or byte quota is refused before its keyed task runs.
resource: /docs/adr/0208-kept-reports-have-a-tenant-quota.md
tags: [larry, adr, executor, tenant, quota]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: seeded sims and larry exec journeys on the build boxes, 2026-11-29}
status: stable
stale_after: 2026-12-27
sources: [src/executor/ledger_reports.rs, src/executor/rlimit.rs, src/executor/ledger_limits.rs, src/executor.rs]
---

# ADR 0208: kept reports and their bounds

## Status

Accepted, 2026-11-29 (larry#781, part of larry#211).

## Context

Receipt keys, the stored tenant id and validated tenant names were already per tenant (ADR 0132,
ADR 0198). The `reports` table had no tenant column and no bound: a keyed task's report was kept for
ever, so one tenant could fill the disk every other tenant writes to (CWE-770). `live_groups` rows
had no tenant either.

## Decision

- Each `reports` and `live_groups` row carries its tenant. A report is read, written and released
  by its own tenant only.
- Three entries of the tenant's limits row (ADR 0181) bound its kept reports: `report_rows`
  (100,000), `report_mib` (4,096) and `report_days` (30). `larry limits name=value` sets them.
- A keyed task claims its row before anything runs, in one immediate transaction. The claim removes
  the tenant's records past `report_days`, answers a record already kept, or inserts a hold while
  the tenant is under both quotas. Else it refuses `ExecError::ReportQuota` and nothing runs.
- A sealed report fills the hold. A run that seals nothing gives its hold back. A killed run leaves
  its hold, which counts as a row until a retry fills it or it expires.
- Each tenant's rows and bytes are one `report_usage` row that triggers move inside the writing
  transaction. A claim reads that row: at 100,000 kept rows it took p50 66 µs (p99 21 ms), where
  counting and summing the rows took p50 21 ms (p99 138 ms). MEASURED on the Toronto build box,
  test profile, 100 claims each.
- A task with no idempotency key keeps no report, so no quota refuses it.
- A row from before this step has no tenant. It counts against nobody, answers the retry whose id
  derives it, and expires 30 days after the store was upgraded.

## Rejected

- Counting after the run, when the report is kept: the body has already run, so refusing the record
  makes a retry run it again, and runs at once all pass a check made apart from the insert.
- Reserving the largest possible report at each claim: it would refuse tenants far under their bytes.
- A quota table of its own: the limits row already has one writer, one command and one damage check.

## Consequences

- The byte quota is an admission bound. Runs claimed before it filled keep their whole reports, so a
  tenant can pass it by at most the reports of the runs it already had in flight.
- After `report_days`, a retry of a finished run's key runs the task again.
- A tenant at quota can raise its entry or wait for the window. Nothing is evicted to make room.
- Terminal session rows keep their own row cap (larry#256).
- The upgrade of a large store is one transaction over every report row.

## Reverse when

Logical-DB owns tenant storage and quotas: move the records there and keep the claim before the run.

## Proof

`a_tenant_at_its_report_quota_is_refused_and_the_others_run` in `tests/tenant_keys_journey.rs`;
`a_run_killed_mid_command_holds_one_report_row_and_its_retry_fills_it` in
`tests/executor_idempotency_journey.rs`; row, byte and day bounds, 100 claims at once, a failed
write, other tenants' names and paths and the upgraded store in `src/executor/sim_reports.rs`.
