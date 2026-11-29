---
type: ADR
title: "ADR 0228: a refused Continue gives up its slot"
description: Which Continue retry identities a full history may evict.
resource: /docs/adr/0228-a-refused-continue-gives-up-its-slot.md
tags: [larry, adr, contracts, workspace, retry, admission]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the sim red on the source of main then green; the 122 contracts tests on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#846, larry#484, R44, E28]
---

# 0228: a refused Continue gives up its slot

Status: accepted, 2026-11-29 (larry#846, part 1 of larry#484).

## Context

The Continue coordinator took a retry slot before it asked the workspace owner and never gave one
back. A disconnected or refusing owner admits nothing, yet after 256 such Continues every later one
was `CapacityExceeded` for the life of the view.

## Decision

- Each slot records what the owner may hold: not admitted, unknown or queued.
- Disconnected and `OwnerRefused` admit nothing. Any other error and a mismatched receipt are
  unknown.
- A slot never goes back to not admitted: a later refusal does not undo an unknown attempt.
- When the history is full, a new command that passed validation takes one not-admitted slot.
  Queued and unknown identities are never evicted. With none to take, the answer is
  `CapacityExceeded` and the owner is not asked.

## Consequences

- An identity that lost its slot may later name other content. Nothing was admitted under it.
- A history of 256 identities the owner may hold still refuses new work until the view is rebuilt.
- Reverse if an owner can admit a Continue and then answer disconnected or `OwnerRefused`. Measure
  by the owner's admission record for each such answer.

## Rejected

- Free the slot on every failure: a refused identity loses its conflict check while there is room,
  and an unknown one could be sent again under other content.
- Raise the bound: it moves the point of total refusal.

## Falsifiers

`crates/larry-contracts/tests/workspace.rs`
(`sim_a_history_of_continues_never_admitted_still_queues_a_valid_one`, 64 seeds). On the source of
main, seed 0 refused command 256 `CapacityExceeded`.

## Left open on larry#484

No surface routes a Continue to the coordinator, and it still lives in `larry-contracts`. No
workspace owner supplies a board yet.
