---
type: ADR
title: The cursor sits on its character
description: The composer draws its cursor on the cell of the character it precedes, at every width and never past the box.
resource: /docs/adr/0216-the-cursor-sits-on-its-character.md
tags: [larry, adr, tui, composer]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the seeded sim run without and with the fix on a build box, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [src/tui/composer.rs, src/tui/sim_composer.rs]
---

# ADR 0216: the cursor is drawn on the cell of the character it precedes

## Status

Accepted, 2026-11-29 (larry#799).

## Context

The composer took the cursor position before it knew whether the character under it fit the row. A
character that wrapped was drawn on the next row while the cursor stayed on the row above. A newline
after a full row put the cursor one column past the box, a combining mark put it beside the cell the
mark is drawn in, and at widths 1 and 2 it left the box.

## Decision

- `Composer::render` wraps a character first and takes the cursor position after, as in GNU Readline.
- A newline under the cursor takes one cell, as the end of the text does.
- A combining mark keeps the cursor on the column of the character it joins.
- The column never passes the last column of the box.

## Rejected

- Clamp the position where the view draws the cursor: the cursor stays inside the box and still points
  at a different character from the one an edit changes.

## Consequences

- A newline under the cursor after a full row adds one row for the cursor.
- Reverse this when a supported terminal is measured to draw a character in a cell other than the one
  `char_width` gives it.
