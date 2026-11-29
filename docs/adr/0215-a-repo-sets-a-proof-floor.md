---
type: ADR
title: "ADR 0215: a repository sets a proof floor, and a run under it is rejected"
description: The floor is a policy row per tenant and repository root, judged by the one derivation the seal and larry verify share.
resource: /docs/adr/0215-a-repo-sets-a-proof-floor.md
tags: [larry, adr, executor, receipt, mutation-testing, policy]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-29}
status: accepted
stale_after: 2027-05-28
sources: [larry#711, larry#301]
---
# ADR 0215: a repository sets a proof floor

## Status

Accepted. This is the third part of larry#301, after ADR 0179.

## Context

ADR 0179 seals how hard a run was tried and refuses nothing. Estate pull requests #285 to #291
changed 500 to 1,300 lines, sampled 1 to 4 mutants each and were accepted. `finish`, the gate of
larry#271, is not on main (open pull request #472), and a delegated task's receipt is sealed in
one place, so the floor goes there.

## Decision

- The floor is a row of `proof_floors` per tenant and repository root, ledger migration 19:
  viable mutants per 100 changed lines (0 to 1,000), percent of them killed (0 to 100) and
  passing journeys (0 to 16). A tenant holds at most 64. The deepest root holding the repo binds.
- `larry floor <repo>` shows the floor that binds. `larry floor <repo> <mutants> <killed>
  <journeys>` sets it. The repo path is resolved, as a task's repository is.
- The floor is read before anything runs. A store that cannot answer runs nothing.
- The report seals the floor in `proof.floor` and every shortfall in `proof.strength.short`.
  The mutants needed are the changed lines times the floor, over 100, rounded up.
- A run with a shortfall is sealed with `accepted: false`. A diff cut at 1 MiB cannot be
  counted, and a sealed floor that cannot be read is never met.
- The seal, acceptance and `larry verify` use one derivation. A strength or verdict that differs
  from it is `Inconsistent`.
- With no row nothing is refused, and the strength is still sealed.
- A run the gate stops (ADR 0201) measured nothing: it seals no proof and no floor, and its
  denial rejects it.

## Consequences

- A repository with a floor rejects a task that names no proof. The planner must name one.
- A speed or cost claim with no number stays recorded in `bare_claims`, not refused.
- Limits. A test run by the mutation command can write the outcomes file itself. Terminal and
  ACP sessions seal no proof; their gate is `finish` (larry#271).
- A verifier judges the floor the receipt sealed. It does not read the repository's floor of
  today, so a later change of policy leaves an old receipt as it was.
- Rejected: a floor file in the repository. The run would clone the bar it is judged by, and a
  change could lower it in the same diff.
- Rejected: a constant or an environment variable. Repositories differ, and the client of a
  remote door must not set the bar it is judged by.
- Rejected: a second `finish` gate beside the seal. Two gates drift, and #472 owns `finish`.
- Reversed if a review of sealed reports finds a declared journey that never ran the program:
  the policy row then carries the repository's own journey list.
