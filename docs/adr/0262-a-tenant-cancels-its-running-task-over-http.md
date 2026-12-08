---
type: ADR
title: "ADR 0262: a tenant cancels its running task over HTTP"
description: How larry serve withdraws a tenant's own running task, and what a foreign ask gets.
resource: /docs/adr/0262-a-tenant-cancels-its-running-task-over-http.md
tags: [larry, adr, serve, executor, withdraw, tenancy]
generated: {by: opencode, at: 2026-12-08}
verified: {by: opencode, method: journey red on the route's absence then green; serve tests and clippy on the build box, 2026-12-08}
status: accepted
stale_after: 2027-06-08
sources: [larry#837, larry#90, larry#772, larry#835, ADR 0221, ADR 0228, ADR 0231, CWE-639]
---

# 0262: a tenant cancels its running task over HTTP

Status: accepted by the Director, 2026-12-08 (larry#837, part 3 of larry#90).
Approved-By: AskUserQuestion d47124da-eb64-4dab-8432-2ff044a424eb/toolu_01Q2WJYho8gxfy4czc7qFncZ
Director answer: "Accept (Recommended)"

## Context

A submit runs a task. A person could stop one only beside the host, with
`larry withdraw <task_id>`. A tenant over HTTP could not stop its own run.

## Decision

- `POST /t/{tenant}/tasks/cancel` takes the submitted document: the same body a
  submit takes, `{"protocol": ..., "task": ...}`. The route is exact, below the
  tenant prefix, on the submit door's command pool (ADR 0228, ADR 0231).
- The door parses and confines the task exactly as a submit does, including the
  required `idempotency_key`. What a submit refuses, a cancel refuses.
- The door derives the run id from the task, the tenant id and the digest the
  same way the run derived it (`identity::run_id`, with the legacy-id stand),
  then marks it through the one fence `larry withdraw` uses
  (`Ledger::withdraw_run`). One route, one owner, no second cancel path.
- Another tenant's ask derives another run id, so it changes nothing and gets
  `404 not_running`, the same answer as an id nobody runs. A key for another
  path's tenant is `401`, at the edge, before the door.
- `200 {"withdrawn": task_id}` names the run. No later effect is dispatched
  and the receipt is rejected with `gate: fence: withdrawn by the operator`.
- Each cancel is counted under its route and has one `answered` line with the
  status its client got, and no second line from the door, as a submit.

## Consequences

- A cancel past the run answers `404`, never a new run: withdrawing is not
  submitting, so a retry of a finished task reads its kept report by submit.
- A body that is not JSON never reaches the door: the edge refuses it. A body
  with no `task` is `400 bad_request`; a task that does not read or names no
  `idempotency_key` is `400 task`.
- MEASURED on the Toronto box (test profile), 24 cancels over one tenant: p50
  0.85 ms, p95 6.07 ms, p99 11.26 ms, peak RSS of `larry serve` 19,848 KiB,
  printed by `cancel::a_tenant_cancels_its_running_task_over_http`.

## Rejected

- The task id in the path or body: one tenant could name another's run
  (CWE-639). The keyed document keeps the tenant scope the submit set.
- A second fence or store flag: two paths that mark a run can disagree, and a
  second one beside `withdraw_run` is a second system (SD-1).

## Falsifiers

- `tests/serve_journey/cancel.rs`
  (`a_tenant_cancels_its_running_task_over_http`,
  `a_foreign_tenant_cancel_changes_nothing_and_is_refused_typed`).
