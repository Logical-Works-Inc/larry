---
type: ADR
title: "ADR 0248: A governed line holds at most 400 characters"
description: Why governance bounds a line's width and why INVARIANTS.md and the ship checklist became indexes over parts.
resource: /docs/adr/0248-a-governed-line-holds-at-most-400-characters.md
tags: [larry, adr, governance, invariants, checklist]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: governance::sim_markdown width sim red on main and green after; larry governance PASS on the split tree, 2026-12-02}
status: accepted
stale_after: 2027-06-02
sources: [larry#871, larry#860, larry#155, ADR 0015, ADR 0205]
---

# 0248: A governed line holds at most 400 characters

Status: accepted, 2026-12-02 (larry#871, part of larry#860).

## Context

The 120-line law (larry#155) was met by packing. INVARIANTS.md held 120 lines and 177,478 bytes;
its median line was 1,052 characters and its longest 9,138, so lines 36 to 120 were 57,718 tokens,
past what one read admits. An agent could not read the rules it must follow before an edit.
docs/product/SHIP.md (57,192 bytes in 120 lines) and the executor codebook part did the same, and
183 lines in 22 governed files were wider than 400 characters.

## Decision

- `larry governance` refuses a governed line wider than 400 characters outside fenced code,
  naming the document, the line and its width (`markdown::MAX_WIDTH`).
- A rule or checklist line that needs more continues on nested `- ` lines under its first; a wide
  table row continues on rows below it, each column in its own column.
- INVARIANTS.md is an index over `docs/invariants/` parts, one or more per organ, in
  `documents::SPLIT` as CODEBOOK.md is (ADR 0205). The ship checklist keeps its steps in
  `docs/product/SHIP.md` and one part per section under `docs/product/ship/`; the next PR is the
  first open line across the parts.
- Every word moved as it was: the split was checked word for word against the old files.

## Consequences

- Each part reads in one pass; a part past 120 lines splits into the next.
- Tests that read the invariants or the checklist read the index and its parts with every
  continuation joined (`tests/support/governed_whole.rs`), so a line split for width still
  matches as one line.
- Rejected: wrapping a packed line in place over plain lines. One rule over many lines breaks
  one-line-per-rule, and the 120-line law still forces packing. A measurement that would reverse
  this: an agent read of a split part that costs more tokens than the packed line it replaced.
