---
type: ADR
title: Each command and each model call of a task or session is its own effect
description: The gate submits one intent per model call, command, session step, apply and proof command, so a withdrawal stops the next one.
resource: /docs/adr/0201-each-command-is-its-own-effect.md
tags: [larry, adr, executor, authority, fence, model, proof]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the journeys and the executor tests on a build box, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [src/executor/gate_steps.rs, src/executor/body.rs, src/executor/author.rs, src/executor/proof_run.rs, src/executor/gate.rs, src/executor/session_turn.rs, src/executor/session_hands.rs, tests/executor_fence_journey.rs, tests/executor_journey/gate.rs, tests/support/acp_intents.rs]
---

# ADR 0201: one fence check, intent and outcome per command and model call

## Status

Accepted, 2026-11-29 (larry#768, larry#769, larry#770 and larry#771, parts 1 to 4 of larry#495).
An outside withdrawal (larry#772) is still open.

## Context

A task was one `Submit` and one owner call. The clone, the model, every acceptance command and the
proof ran inside it. Authority was judged once, so a withdrawal after the first command stopped
nothing, and the journal could not say which command a killed run died in. After larry#768 every
completion of a brief and every "before" measure still ran inside the one task effect, and the
proof commands ran inside one effect.

## Decision

- The task effect is the clones and the reading of the brief's files. It sends nothing to a model
  and runs no command.
- Each "before" measure is its own effect, under `<task>/proof/before/<n>`.
- Each completion is its own effect, under `<task>/model/<n>`, bound to the digest of the exact
  request bytes. It needs `model.invoke`, `net.egress` and `file.write`.
- Each acceptance command is its own effect, under `<task>/command/<n>`.
- Each journey, "after" measure and the mutation run is its own effect, under
  `<task>/proof/journey/<n>`, `<task>/proof/after/<n>` and `<task>/proof/mutants`.
- Each effect has its own admission lease (`Runtime::renew_validity`), display, intent, fence check
  and journaled outcome. Its work runs only inside that effect's owner reach, once.
- A refused effect ends the task. No later request is sent and no later command spawns. The sealed
  report names the refusal, is rejected and holds no proof.
- Once the deadline is spent no later proof command starts, so none is an effect.
- The run's budget is 114: the task effect, 64 model calls, 16 commands, 8 "before" measures, 16
  journeys, 8 "after" measures and the mutation run.
- The fence's offline ceiling is the same 114. The operator's policy and fence action are read once
  before the run, so the run's named work is its offline exposure. The default of 64 refused the
  64th call of a 64-file brief.
- `LARRY_FENCE_CONTROL=revoke-before:<n>`, `revoke-model:<n>` and `revoke-after:<n>` withdraw the
  effect of "before" measure, model call or command `n`, counting from zero. After the last
  acceptance command, `revoke-after` counts on through the journeys, "after" measures and mutants.

## Terminal and ACP sessions (larry#771)

- The setup is the session's first effect: it opens the copy of the folder and builds the redactor.
  It needs every scope the session's isolation requires, as the one session effect did.
- Each model call is its own effect, under `<task>/model/<n>`, bound to the session digest and the
  exact request bytes. It needs `model.invoke` and `net.egress`. A retry after a window refusal or
  a dropped tool protocol is its own call. A failed call is journaled failed.
- Each approved command, read, edit and patch is its own effect, under `<task>/step/<n>`, bound to
  the session digest and the words the person approved. A host command needs `process.spawn`,
  `model.command` and `net.egress`; a confined command `process.spawn`; a read `file.read`; an
  edit or patch `file.write`. A declined step is no effect.
- The apply of the change is its own effect, under `<task>/apply`, after the person's yes.
- A refused effect ends the session as a refusal naming it. The report keeps what ran, names the
  refusal in `denied` and is rejected. A refused apply leaves the folder unchanged.
- A session's runtime holds 1,035 effects: the setup, 777 model calls (256 steps, each after at
  most two refused replies, 8 window shrinks and one dropped tool protocol), 256 steps and the
  apply. Recovery restores every journal under these bounds, which hold a task's journal too.
- `revoke-model:<n>` withdraws model call `n`; `revoke-after:<n>` withdraws the step, or the apply,
  that follows `n` steps.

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
- A model call or command a dead run left open is not sent or run again.
- A run the gate stops seals no `proof` member.
- Each command and model call now costs journal writes and a sync. MEASURED on a build box
  through `larry acp`: the 256-step journey's median of five runs is 4.98 s before and 5.33 s
  after larry#771, about 0.7 ms an effect. A `larry exec` p99 is NOT RUN.
- Reverse this when a measured `larry exec` p99 shows the per-effect sync past the budget; then
  group the syncs, never the intents. Revisit the offline ceiling when the executor reads a live
  authority source (larry#772).
