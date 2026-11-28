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
sources: [larry#701, larry#710, larry#301]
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
- Mutants (larry#710): `proof.mutants` names a command and the cargo-mutants `outcomes.json`
  it writes. A file there before the command is not its receipt. The file is read once, at most
  4 MiB, never through a link, by the reader the mutation verdict uses.
- Only a caught or missed mutant on a line the diff adds counts, each once. One listed with both
  outcomes was not killed. A diff that was cut counts none.
- The strength adds the changed lines, mutants sampled and killed, and mutants per 100 changed
  lines in thousandths. The terminal pane and the strength read a diff with one reader.
- A mutation run that proves nothing is sealed with its `fault` and counts no mutant. Its exit
  status is not a gate, because a surviving mutant exits non-zero.

## Consequences

- A proof command's result keeps the last 4 KiB of each stream.
- The repository floor is not in this part. larry#301 stays open for it, and `accepted` is
  unchanged.
- Larry cannot prove the command ran the mutants. A command that writes a false file is the
  delegator's declaration, and the sealed command shows what it was.
- Limits. That a journey drives the built program is the delegator's declaration. Terminal and
  ACP sessions seal no proof; their gate is `finish` (larry#271, open pull request #472).
- Rejected: counts the agent reports about itself. A forger and a mistake both pass.
- Rejected: one pull request for the whole of larry#301. It planned 173 mutants, and the
  verdict job reads at most 100 artifacts, so it failed closed.
- Reversed if a review of sealed reports finds a declared journey that never ran the program:
  the repository's policy row then carries its own journey list.
