---
type: ADR
title: Each command of a task is its own effect
description: The gate submits one intent per acceptance command and one for the proof commands, so a withdrawal stops the next one.
resource: /docs/adr/0201-each-command-is-its-own-effect.md
tags: [larry, adr, executor, authority, fence]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the journey run on main and on the branch and the executor tests on a build box, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [src/executor/gate_steps.rs, src/executor/body.rs, tests/executor_fence_journey.rs]
---

# ADR 0201: one fence check, intent and outcome per command

## Status

Accepted, 2026-11-29 (larry#768, part 1 of larry#495). Model calls (larry#769), proof commands one by
one (larry#770), session steps (larry#771) and an outside withdrawal (larry#772) are still open.

## Context

A task was one `Submit` and one owner call. The clone, the model, every acceptance command and the
proof ran inside it. Authority was judged once, so a withdrawal after the first command stopped
nothing, and the journal could not say which command a killed run died in.

## Decision

- The task effect is the clone, the first measures and the model step.
- Each acceptance command is its own effect, under `<task>/command/<n>`.
- The proof commands are one effect, under `<task>/proof`, only when the plan starts a command.
- Each effect has its own admission lease (`Runtime::renew_validity`), display, intent, fence check
  and journaled outcome. Its work runs only inside that effect's owner reach, once.
- A refused effect ends the task. No later command spawns. The sealed report names the refusal, is
  rejected and holds no proof.
- The run's budget is 18: the task effect, 16 commands and the proof.
- `LARRY_FENCE_CONTROL=revoke-after:<n>` withdraws the effect of command `n`, counting from zero.

## Rejected

- Check the fence from inside the one owner call: no intent and no outcome per command is recorded.
- Stretch the one lease to the task deadline: the default deadline is one day, so authority would
  stay good for a day.
- One run per task with many operations: one succeeded effect completes a run.

## Consequences

- A killed run's journal holds one run per effect: the finished ones completed, the open one unknown.
- A run the gate stops seals no `proof` member.
- Each command now costs journal writes and a sync. That latency is NOT RUN.
- A model call and a session step are still not fenced one by one (larry#769, larry#771).
- Reverse this when a measured `larry exec` p99 shows the per-command sync past the budget; then
  group the syncs, never the intents.
