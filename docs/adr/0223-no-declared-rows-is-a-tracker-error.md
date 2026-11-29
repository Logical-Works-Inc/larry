---
type: ADR
title: No declared rows is a tracker error
description: A specification that yields no cell row or no falsifier row fails the governance drift check instead of skipping it.
resource: /docs/adr/0223-no-declared-rows-is-a-tracker-error.md
tags: [larry, adr, governance, tracker]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the new sim run without and with the fix and `larry governance` on a build box, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [src/governance/tracker.rs, src/governance/tracker/sim_pages.rs]
---

# ADR 0223: no declared rows is a tracker error

## Status

Accepted, 2026-11-29 (larry#520).

## Context

`larry governance` compared the tracker's cells and falsifiers with `specification.md` only when the
specification yielded rows. A moved heading or a changed row pattern yields none, and tracker data
with any content then passed.

## Decision

- No declared cell row is its own tracker error.
- No declared falsifier row is its own tracker error.
- The inventory comparisons run only when there are rows to compare with.

## Rejected

- Compare the tracker with the empty list: an empty tracker still passes, and a lost pattern reads as
  a hundred unknown ids instead of one cause.

## Consequences

- A repository with a tracker and no cell or falsifier table fails `larry governance`.
- Reverse this when the tracker is allowed to exist with no cells or falsifiers to track.
