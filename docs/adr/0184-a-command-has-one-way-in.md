---
type: ADR
title: "ADR 0184: a command has one way in"
description: Why Runtime::submit, Runtime::submit_displayed and the unjournaled queue behind them are removed.
resource: /docs/adr/0184-a-command-has-one-way-in.md
tags: [larry, adr, runtime, ingress, tenant, admission]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: an_oversized_payload_through_submit_is_refused red then green; larry-runtime tests on the build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#485, E47, E28, ADR 0020, ADR 0025]
---

# 0184: a command has one way in

Status: accepted, 2026-11-28 (larry#485).

## Context

`Runtime::submit` and `Runtime::submit_displayed` were public. They put a command in a queue in
memory and a tick journaled it later. That door negotiated nothing, did not read the
`max_payload_bytes` ceiling and did not count the tenant's share. A command past the ceiling was
admitted and authorized. One tenant filled all 256 slots and every other tenant was refused.

## Decision

- The two methods are deleted with the queue behind them. `Runtime::submit_protocol` is the one
  way a command enters. The executor already used only this door.
- `TickReport::duplicates` is deleted. The door answers `CommandAcceptance::DuplicateReplay`.
- Tests use a client in `tests/support` that presents a headless offer to `submit_protocol`.

## Consequences

- A refusal comes back from the call, not from the next tick: payload ceiling, codec, run tenant,
  tenant share, full pending set (`ProtocolError::Overloaded`), display, conflicting retry.
- Refusals that need the run's state stay at the tick: run limit, transition, effect limit,
  duplicate operation, a stale display epoch.
- An acknowledged command is durable. The journal now holds commands when they are submitted and
  acceptances when they are reduced.
- A cancellation acknowledged beside a held submit is seen by the same tick, which denies the
  submit `NotApproved`. Before, a queued cancel was seen one tick later. Nothing runs either way.
- A file journal syncs once for each submitted command.
- One test of the deleted queue's retry is removed. The door's retry is held by
  `sim_a_retry_after_a_sync_refusal_is_refused_and_a_restore_admits_once`.
- MEASURED on the Toronto build box, in-memory journal, one run each, submit and tick at 60,000
  recorded runs: p50 582 us before and 571 us after, p95 3500 and 2354, p99 4816 and 3474, peak
  RSS 299.4 and 303.2 MiB.
- Reverse if a host needs more commands a second than one sync each allows. Measure p99 of
  `submit_protocol` on its journal file, then batch the sync inside the one door.

## Rejected

- Route `submit` through `admit` and keep it public: two doors would remain, one with no
  negotiation, no named client and no headless rule.
- Keep it for tests only: a queue that only tests use proves nothing about the shipped path.

## Falsifiers

`crates/larry-runtime/tests/sim_one_door.rs` (`an_oversized_payload_through_submit_is_refused`,
`sim_tenant_a_fills_ready_and_tenant_b_still_admits`, 1,000 seeds). Both fail on the old source.
