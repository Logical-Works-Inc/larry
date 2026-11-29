---
type: ADR
title: "ADR 0178: a load has a total and a kept origin is named"
description: "One governed load holds at most 16 MiB, and an origin eval cannot report on standard error is named on its card."
resource: /docs/adr/0178-a-load-has-a-total-and-a-kept-origin-is-named.md
tags: [larry, adr, governance, eval]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run on oracle, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#527, larry#475, larry#343, larry#399, /docs/adr/0010-governance-checker-in-rust.md, /docs/adr/0169-a-secondary-fault-is-one-typed-event.md]
---

## Status

Accepted. Number 0178: `main` holds numbers up to 0176 and an open pull
request holds 0177.

## Context

`larry governance` bounds one document at 2 MiB and the set at 4,096
documents, and keeps every admitted text in memory. The two together admit
8 GiB (ESTIMATE). `larry eval` wrote the line for an origin it could not
remove to standard error and dropped the write result, so with that stream
gone nothing anywhere said an origin was left.

## Decision

One load holds at most 16 MiB of document text. Each file is read with the
smaller of its own bound and the room left, so the load never holds more than
the bound and the one byte that proves a file passed it. The first document
that does not fit refuses the whole load, naming the bound, that document,
and the documents and bytes admitted before it. The governed tree holds under
1 MiB (MEASURED, 2026-11-28), so the bound leaves it room to grow 16 times.

The origin-kept event is a `Fault::OriginKept` on the `Faults` channel of ADR
0169, which is the one writer of secondary faults. `Faults::emit_to` answers
the write fault of the operator's line, which `emit` only counts. The arm does
not stop for it, because a cleanup fault never aborts an arm (larry#343) and
the tasks are paid for. The card names each such origin in
`unreported_origins`, and after the last task the arm exits 1 with
`EvalError::Unreported`. A card without one has no such member.

Eval is where ADR 0169's rule that a secondary fault never changes the primary
outcome gains one edge. The scores do not change. The exit status does, only
when the operator was told nothing, because a count carried to the next line
has no next line when the arm is over.

`Origin` has no `Drop` any more: a destructor cannot return the write fault,
so every removal goes through one reporter.

## Consequences

A panic inside a task now leaves its origin for the next sweep, which already
owns what a killed run leaves.

Rejected: checking the total after the load, when the memory is already
spent. Rejected: stopping the arm at the first refused line, which drops
tasks already paid for. Rejected: writing the line to standard output, which
carries one card and nothing else. Rejected: a second writer in eval beside
`Faults`, which would format and count the same line twice over.

A governed tree that legitimately passes 8 MiB reverses the 16 MiB figure.
