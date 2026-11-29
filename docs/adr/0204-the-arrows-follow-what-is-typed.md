---
type: ADR
title: The arrows follow what is typed
description: A completed word starts the popup selection over, and a recalled entry keeps Up and Down on the history.
resource: /docs/adr/0204-the-arrows-follow-what-is-typed.md
tags: [larry, adr, tui, composer]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the sims and the terminal journey run without and with the fix on a build box, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [src/tui/composer.rs, src/tui/sim_popup.rs, tests/support/tui_queue.rs]
---

# ADR 0204: a completion is an edit, and a recalled entry stays on the history

## Status

Accepted, 2026-11-29 (larry#784).

## Context

Tab completed the selected command and kept its row selected. The completed word has one popup row, so
any lower row selected nothing and Enter refused `/stop` as an unknown command. A recalled slash
command matched the popup, so the next Up or Down moved the popup and the history could not be left.

## Decision

- A Tab completion starts the popup selection and the history recall over, like any edit.
- While a history entry is recalled, Up and Down walk the history, never the popup.
- Any edit of a recalled entry gives the arrows back to the popup.

## Rejected

- Clamp the selected row to the popup length: it hides the stale index and leaves the history trapped.
- Keep slash commands out of the history: a person loses the commands they ran.

## Consequences

- The popup rows of a recalled command are shown, and the arrows move them only after an edit.
- Reverse this when people are measured choosing a popup row of a recalled command more often than
  walking past it.
