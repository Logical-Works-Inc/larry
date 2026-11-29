---
type: ADR
title: "ADR 0179: a receipt seals the journeys it ran and the numbers measured before and after"
description: The task report seals what the run tried beside its acceptance commands and the strength derived from it, and larry verify derives it again.
resource: /docs/adr/0179-a-receipt-seals-its-journeys-and-numbers.md
tags: [larry, adr, executor, receipt, verification]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#701, larry#301]
---
# ADR 0179: a receipt seals its journeys and numbers

## Status

Accepted. Main holds 0175 and 0176, and open pull requests name 0177, 0178 and 0181.

## Context

Estate pull requests #285 to #291 changed 500 to 1,300 lines. Their receipts said "accepted"
and said nothing of what had been tried. A speed claim needed no number. larry#301 asks for a
proof strength and a repository floor. It lands in parts, each small enough for the mutation
lane to judge (larry#558). This is the first part: the evidence and its seal.

## Decision

- A task document may carry `proof`: up to 16 journeys, up to 8 numbers (`speed` or `cost`,
  each a command) and the claims the change makes. `larry_submit_task` takes the same member.
- Larry runs each proof command itself, under the task's confinement and deadline. "Before"
  numbers run on a second clone of the base. The diff is taken before the journeys and "after"
  numbers, so what they write is not the change.
- A proof command is cancelled as an acceptance command is (larry#506): a cancel before or
  during it kills its group and seals nothing.
- The report seals the evidence and `proof.strength` derived from it: journeys passed, numbers
  measured on both sides and bare claims.
- `larry verify` derives the strength again from the sealed evidence. A strength that differs,
  or is missing beside a proof, is `Inconsistent`. It prints the strength it derived.
- A claim with no number measured before and after is listed in `bare_claims`. It is recorded,
  not refused.
- A member of `proof` this version does not run is refused by name, never ignored.

## Consequences

- A proof command's result keeps the last 4 KiB of each stream.
- Mutants and the repository floor are not in this part. larry#301 stays open for them, and
  `accepted` is unchanged.
- Limits. That a journey drives the built program is the delegator's declaration. Terminal and
  ACP sessions seal no proof; their gate is `finish` (larry#271, open pull request #472).
- Rejected: counts the agent reports about itself. A forger and a mistake both pass.
- Rejected: one pull request for the whole of larry#301. It planned 173 mutants, and the
  verdict job reads at most 100 artifacts, so it failed closed.
- Reversed if a review of sealed reports finds a declared journey that never ran the program:
  the repository's policy row then carries its own journey list.
