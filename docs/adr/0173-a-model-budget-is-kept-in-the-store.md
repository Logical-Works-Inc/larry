---
type: ADR
title: "ADR 0173: a model budget is kept in the store"
description: Why the tenant model budget lives in executor.db, so every door of a state directory spends from one budget.
resource: /docs/adr/0173-a-model-budget-is-kept-in-the-store.md
tags: [larry, adr, model, budget, storage]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: a_token_budget_spent_by_exec_refuses_the_terminal_session red then green; budget tests on the build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#672, larry#204, ADR 0118]
---

# 0173: a model budget is kept in the store

Status: accepted, 2026-11-28 (larry#672). Replaces the process-local limiter of ADR 0118.

## Context

`larry exec`, a terminal session, `larry mcp` and `larry acp` are separate processes. The
limiter of ADR 0118 lived in memory, and a terminal session built a new one for itself. Each
door started at zero: after `exec` spent a budget, a session sent its request all the same.

## Decision

- `executor.db` keeps one `model_budgets` row per tenant and route (migration 13): spent and
  held tokens, spent and held micro-dollars.
- The limiter keeps the arithmetic and the refusals over a book. The store is the executor's
  book. Each update is one immediate transaction, so no two doors admit from one reading.
- A brief and a terminal session build their client through one function (`run_client`).
- A tenant holds at most 256 route rows, so one tenant never fills the table for another.
- A row that cannot be read admits nothing.

## Consequences

- A budget is a total per state directory, tenant and route. It does not reset when a process
  ends. To spend more, a person raises the variable.
- Spend is recorded with no budget set too, so a budget set later counts it. Spend from
  before this change is not counted.
- A process killed in mid-call leaves its hold counted. The gateway may have billed it.
- `larry model`, the operator's one-call gateway check, has no state directory and keeps its
  book in memory. It does not count against the budget.
- MEASURED on the Oracle build box, 512 calls: one hold and settle takes p50 8.6 ms,
  p95 13.5 ms and p99 20.1 ms. A model call takes far longer.
- Reverse if a person needs a budget per day or month (add the period to the row), or if the
  p99 passes 50 ms on a supported host.

## Rejected

- One shared limiter in memory: the doors are separate processes.
- A file under a lock: state that outlives a run lives in the database.
- Releasing the hold of a dead process: it would admit spend the gateway already billed.

## Falsifiers

`tests/support/acp_budget.rs` (`a_token_budget_spent_by_exec_refuses_the_terminal_session`,
`a_token_budget_spent_by_a_session_refuses_every_later_door`) and
`executor::ledger::budgets::tests` (`sim_two_doors_spending_at_once_never_pass_the_budget`,
`sim_a_hold_outlives_its_door_and_a_failed_call_releases_it`,
`sim_the_stored_budget_is_bounded_per_tenant_and_counts_whole`,
`sim_a_damaged_budget_row_admits_nothing`).
