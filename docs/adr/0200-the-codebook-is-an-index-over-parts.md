---
type: ADR
title: "ADR 0200: the codebook is an index over one part per organ"
description: CODEBOOK.md keeps its name as an index; its rows live in docs/codebook/, read as one document.
resource: /docs/adr/0200-the-codebook-is-an-index-over-parts.md
tags: [larry, adr, governance, codebook]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#763, larry#155]
---
# ADR 0200: the codebook is an index over parts

## Status

Accepted. It extends ADR 0015 to a fourth document.

## Context

CODEBOOK.md held one row per module and was 120 lines, the size law's limit. Nearly every pull
request adds or edits a row, so a green pull request conflicted when another landed (#700, #707,
#719, #725, #752). The checker did not govern CODEBOOK.md at all.

## Decision

- CODEBOOK.md is an index: frontmatter, the reading rule and a link to each part.
- One part per organ in `docs/codebook/`. Rows and module-map bullets moved with no word changed;
  the one line that held two rows is two rows.
- `documents::DOCUMENTS` and `documents::SPLIT` name it, so `larry governance` requires it, holds it
  and each part to the document rules and reads them as one document.
- The ADR citation test reads the index and every part.

## Consequences

- A pull request that adds a row edits one part. Two that edit neighbouring rows of one organ still
  conflict, and a part that reaches 120 lines is split in turn.
- An open pull request that edits CODEBOOK.md moves its row to the organ's part when it merges main.
- Rejected: a higher line limit for this one file. It breaks the size law and keeps the collisions.
- Rejected: one file per module. About 80 files to hold a line each.
- Reversed if parts still make most green pull requests stale: rows then move beside their modules.
