---
type: ADR
title: "ADR 0221: a person withdraws a running Larry task from outside it"
description: Why a withdrawal is one tenant-keyed row of executor.db, read before each effect and ended as the report seals.
resource: /docs/adr/0221-a-person-withdraws-a-running-task.md
tags: [larry, adr, executor, security]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: withdraw journeys, seeded sims and clippy on the oracle box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#772, larry#495]
---

# 0221: A person withdraws a running task from outside it

## Status

Accepted, 2026-11-29 (larry#772, part of larry#495).

## Context

The only fence action was `LARRY_FENCE_CONTROL`, read from the environment before the task starts. A person
who saw a running task do the wrong thing could not stop its later effects without killing the process, which
seals no report.

## Decision

- A run holding its lock is one row of `running_tasks` in `executor.db`, keyed by tenant and task.
- `larry withdraw` lists the selected tenant's running tasks. `larry withdraw <task>` marks one withdrawn.
  A tenant reaches only its own rows. Neither makes a store where none is.
- The run reads its row before each effect and revokes that operation on the runtime fence. While a command
  or the task's clone runs it reads the row at gaps that double from one 25 ms cancel poll to 20, so the
  group is killed within about 500 ms (larry#963). A clone ended so seals the same rejected report.
- The row is deleted as the report is sealed, in one statement that returns the mark. A withdrawal accepted
  before it rejects the run. One asked after it finds no running task.
- A withdrawn run seals a rejected report with `gate: fence: withdrawn by the operator` and no proof.
- A store that cannot answer ends the run. It never reads as "not withdrawn".

## Rejected

- A marker file in the state directory. It has no tenant key and no atomic end as the report seals, so a
  withdrawal could be accepted and then ignored.
- A signal to the executor process. It names a process, not a task or a tenant, and one process may serve
  many tasks.

## Consequences

- Each effect costs one indexed read, and each running command at most two reads a second once its first has passed (larry#963).
- Only executor tasks are listed: `larry exec`, `larry_submit_task` and eval. A terminal or ACP session has
  its own stop and is not listed.
- A model call already in flight finishes. No later one is sent.
- A killed run leaves a row. The next read of the tenant's runs drops it, because no process holds its lock.

## Reversal

Reverse the read during a command when a measured command loses more than 1 percent of its wall time to it. Reverse the
row when the durable journal moves to `lgwks_bot` and takes a fence action from another process.
