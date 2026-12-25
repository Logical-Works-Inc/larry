---
type: ADR
title: "ADR 0228: a task is submitted over HTTP"
description: How larry serve takes a tenant's task, what it refuses before the executor opens, and what it answers.
resource: /docs/adr/0228-a-task-is-submitted-over-http.md
tags: [larry, adr, serve, executor, protocol, idempotency]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: four journeys red on the route's absence then green; serve tests and clippy on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#835, larry#90, larry#101, larry#834]
---

# 0228: a task is submitted over HTTP

Status: accepted, 2026-11-29 (larry#835, part 1 of larry#90, E47).

## Context

`larry serve` answered probes and counts. A task could enter only through a door on the host.

## Decision

- `POST /t/{tenant}/tasks` takes `{"protocol": {"min", "max", "capabilities"}, "task": {...}}`,
  sent as `Content-Type: application/json`: the edge answers any other type `415` (larry#1068, CWE-352).
- The run is a command on the app's own pool (64 threads), so it holds no tenant's worker.
- The door refuses in this order, before the executor opens anything: a body that is not an offer
  and a task (`400 bad_request`), an offer this runtime does not speak (`400 protocol`), a task
  that does not read or names no idempotency key (`400 task`), a tenant at 8 running or a host at
  32 (`429 overloaded` with a retry of 4 ticks).
- The offer is judged by `agreed_version`, the same function `Runtime::submit_protocol` uses.
- The run is the executor's remote door: the tenant's stored policy, confined commands, and a
  gate that sends each effect through `submit_protocol` with intent, authority and receipt.
- The answer is the sealed report byte for byte. A retry of the key reads it and runs nothing.
- A report past the edge's 1 MiB body ceiling is `500 report_too_large` with its ids, never cut.
- A cause the client made is told to it. Any other is `500 host_fault`; the cause goes to the
  operator's standard error only.

## Consequences

- A request is held at most 300 s, then the edge answers `504`. The run goes on and a retry reads
  its report, or `409 still_running` while it runs.
- A stop waits for the runs in flight, each inside its tenant's time ceilings (READ, lgwks_bot
  10.1.0 command pool). A client cancels with larry#837.
- A client lists and reads receipts with larry#836.
- MEASURED on the Oracle box (4 cores, shared, test profile), 10,000 submits from 16 clients,
  one fresh run in 1,000 and the rest retries, two runs, 0 errors in both. At load 3.5: p50
  22.4 ms, p95 60.6 ms, p99 104.9 ms, 17.4 s wall, peak RSS of `larry serve` 56,264 KiB. At load
  25: p50 52.9 ms, p95 131.4 ms, p99 188.3 ms, 38.5 s wall, 52,696 KiB.
- That is 576 and 260 requests a second, far below the 10,000 that larry#92 must prove.
- Reverse the command pool if it is what holds a retry back once larry#92 profiles this path.

## Rejected

- The run on the tenant's worker: every other request of that tenant waits for the whole run.
- `202` and a poll: there is no read route yet, so the client would have nothing to poll.
- The pool's own limits as the only cap: its refusal is an untyped `503` with no retry tick.
- A second protocol check written in `serve`: two copies of one rule drift.

## Falsifiers

- `tests/serve_journey/submit.rs`
  (`two_tenants_submit_over_http_and_a_kill_runs_nothing_twice`,
  `a_submission_the_door_refuses_writes_nothing`,
  `a_tenant_at_its_running_cap_is_told_when_to_retry`,
  `ten_thousand_submits_are_served_with_no_error`).
- `serve::submit::sim` (`sim_the_caps_hold_under_every_seeded_schedule`,
  `sim_a_thousand_requests_at_once_take_no_more_than_the_caps`,
  `sim_a_hostile_body_is_refused_typed_and_writes_nothing`).
