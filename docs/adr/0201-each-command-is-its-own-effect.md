---
type: ADR
title: Each command and each model call of a task is its own effect
description: The gate submits one intent per model call, per acceptance command and for the proof commands, so a withdrawal stops the next one.
resource: /docs/adr/0201-each-command-is-its-own-effect.md
tags: [larry, adr, executor, authority, fence, model]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the journeys and the executor tests on a build box, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [src/executor/gate_steps.rs, src/executor/body.rs, src/executor/author.rs, src/executor/gate.rs, tests/executor_fence_journey.rs, tests/executor_journey/gate.rs]
---

# ADR 0201: one fence check, intent and outcome per command and model call

## Status

Accepted, 2026-11-29 (larry#768 and larry#769, parts 1 and 2 of larry#495). Proof commands one by
one (larry#770), session steps (larry#771) and an outside withdrawal (larry#772) are still open.

## Context

A task was one `Submit` and one owner call. The clone, the model, every acceptance command and the
proof ran inside it. Authority was judged once, so a withdrawal after the first command stopped
nothing, and the journal could not say which command a killed run died in. After larry#768 every
completion of a brief still ran inside the one task effect.

## Decision

- The task effect is the clone, the first measures and the reading of the brief's files. It sends
  nothing to a model.
- Each completion is its own effect, under `<task>/model/<n>`, bound to the digest of the exact
  request bytes. It needs `model.invoke`, `net.egress` and `file.write`.
- Each acceptance command is its own effect, under `<task>/command/<n>`.
- The proof commands are one effect, under `<task>/proof`, only when the plan starts a command.
- Each effect has its own admission lease (`Runtime::renew_validity`), display, intent, fence check
  and journaled outcome. Its work runs only inside that effect's owner reach, once.
- A refused effect ends the task. No later request is sent and no later command spawns. The sealed
  report names the refusal, is rejected and holds no proof.
- The run's budget is 82: the task effect, 64 model calls, 16 commands and the proof.
- The fence's offline ceiling is the same 82. The operator's policy and fence action are read once
  before the run, so the run's named work is its offline exposure. The default of 64 refused the
  64th call of a 64-file brief.
- `LARRY_FENCE_CONTROL=revoke-model:<n>` and `revoke-after:<n>` withdraw the effect of model call
  or command `n`, counting from zero.

## Rejected

- Check the fence from inside the one owner call, between files or commands: no intent and no
  outcome per step is recorded.
- Stretch the one lease to the task deadline: the default deadline is one day, so authority would
  stay good for a day.
- One run per task with many operations: one succeeded effect completes a run.
- Authenticate the fence again between effects to stay under 64: no authority source is read there,
  so the ceiling would bind nothing.

## Consequences

- A killed run's journal holds one run per effect: the finished ones completed, the open one unknown.
- A model call a dead run left open is not sent again.
- A run the gate stops seals no `proof` member.
- Each command and model call now costs journal writes and a sync. That latency is NOT RUN.
- A session step is still not fenced one by one (larry#771).
- Reverse this when a measured `larry exec` p99 shows the per-effect sync past the budget; then
  group the syncs, never the intents. Revisit the offline ceiling when the executor reads a live
  authority source (larry#772).
