---
type: ADR
title: "ADR 0226: a retry needs no room"
description: Why a full pending set refuses only new commands and answers every used identity.
resource: /docs/adr/0226-a-retry-needs-no-room.md
tags: [larry, adr, runtime, ingress, tenant, admission]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the sim red on the source of main then green; the 876 runtime tests on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#491, larry#485, E28, E47, ADR 0184]
---

# 0226: a retry needs no room

Status: accepted, 2026-11-29 (larry#491).

## Context

larry#491 was found on a ready pass that ADR 0184 later deleted. Its second half stayed: the one
door read the size of the pending set before it read the identity of the command. With 256 commands
pending, a retry of an acknowledged command was refused `Overloaded` with a 4-tick retry, although
it takes no place. A tenant that retried a durable command after a lost reply could not learn that
the runtime held it while other tenants kept the set full.

## Decision

- A command needs room only when neither the journal nor the rows of retired runs hold its identity.
- The door refuses `Overloaded` only a command that needs room.
- Admission checks the tenant share, the pending bound and the journal reserve under the same rule.
- A used identity is answered by the journal: replay, conflict, foreign tenant or retired run.

## Consequences

- A full set gives a used identity the same answer as an empty one. Nothing is written.
- A new command reads the retired rows once more. With no retired run there is no row to read.
- Reverse if retries of used identities can be sent faster than the door can answer them. Measure
  the p99 of a retry at a full set.

## Rejected

- Drop the door check and let admission refuse: the typed `Overloaded` retry delay of E47 is lost.
- A queue of waiting commands: ADR 0184 deleted it, and a command that waits is not durable.

## Falsifiers

`crates/larry-runtime/tests/sim_one_door.rs`
(`sim_a_duplicate_behind_a_full_pending_set_is_answered_this_tick`, 256 seeds). On the source of
main, seed 0 refused the retry of a held command `Overloaded`.
