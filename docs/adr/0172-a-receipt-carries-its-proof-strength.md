---
type: ADR
title: "ADR 0172: a receipt carries its proof strength, and a run under its repo's floor is rejected"
description: The task report seals the evidence of how hard a run was tested and the strength derived from it; the floor is a policy row per tenant and repo, and larry verify derives it again.
resource: /docs/adr/0172-a-receipt-carries-its-proof-strength.md
tags: [larry, adr, executor, receipt, mutation-testing, policy]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#301]
---
# ADR 0172: a receipt carries its proof strength

## Status

Accepted. 0170 is on main, and the open pull requests #691 and #693 both name 0171.

## Context

Estate pull requests #285 to #291 changed 500 to 1,300 lines and sampled 1 to 4 mutants each.
Their receipts said "accepted" and said nothing of how little had been tried. A speed claim
needed no number. `finish`, the verification gate of larry#271, is not on main (open PR #472),
and a delegated task's receipt is sealed in one place, so the floor goes there.

## Decision

- A task document may carry `proof`: a mutation command and the repo-relative `outcomes.json`
  it writes, up to 16 journeys, up to 8 numbers (`speed` or `cost`, each a command), and the
  claims the change makes. `larry_submit_task` takes the same member.
- Larry runs each proof command itself, under the task's confinement and deadline. "Before"
  numbers run on a second clone of the base. The diff is taken before journeys, "after" numbers
  and the mutation run, so what they write is not the change.
- A proof command is cancelled as an acceptance command is (larry#506): a cancel before or during
  it kills its group and seals nothing.
- The report seals the evidence and `proof.strength` derived from it: changed lines, viable
  mutants sampled and killed, mutants per 100 lines, journeys passed, numbers measured, bare
  claims and every shortfall.
- A mutant counts when it is `CaughtMutant` or `MissedMutant` on an added line of the sealed
  diff, once. An outcomes file that was there before the command proves nothing.
- The floor is a row of `proof_floors` per tenant and repository root: mutants per 100 changed
  lines, percent killed, journeys. The deepest root holding the repo binds. `larry floor`
  shows and sets it. With no row nothing is refused, and the strength is still sealed.
- A run with a shortfall is sealed with `accepted: false` and the shortfall names the floor.
  A diff cut at 1 MiB cannot be counted, and a floor that cannot be read is never met.
- `larry verify` derives the strength again from the sealed evidence. A strength that differs,
  or is missing beside a proof, is `Inconsistent`. It prints the strength it derived.
- A claim with no number measured before and after is listed in `bare_claims`. It is recorded,
  not refused.

## Consequences

- A repo with a floor rejects a task that names no proof. The planner must name one.
- A proof command's result keeps the last 4 KiB of each stream.
- Limits. That a journey drives the built program is the delegator's declaration. A test run by
  the mutation command can write the outcomes file itself. Terminal and ACP sessions seal no
  proof; their gate is `finish` (larry#271).
- Rejected: counts the agent reports about itself. A forger and a mistake both pass.
- Rejected: a second `finish` gate beside the seal. Two gates drift, and #472 owns `finish`.
- Rejected: a floor as a constant or an environment variable. Repos differ, and the client of a
  remote door must not set the bar it is judged by.
- Reversed if a review of sealed reports finds a declared journey that never ran the program:
  the policy row then carries the repo's own journey list.
