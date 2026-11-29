---
type: ADR
title: The history gives the draft back
description: The composer keeps the typed draft while the history is walked and Down past the newest entry returns it.
resource: /docs/adr/0222-the-history-gives-the-draft-back.md
tags: [larry, adr, tui, composer]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the sim and the terminal journey run without and with the fix, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [src/tui/composer.rs, src/tui/sim_popup.rs, tests/support/tui_queue.rs]
---

# ADR 0222: Down past the newest history entry gives the typed draft back

## Status

Accepted, 2026-11-29 (larry#810).

## Context

Up on the first line wrote the recalled entry over the typed text, and Down past the newest entry
cleared the box. One stray Up lost the task being typed, and no key brought it back.

## Decision

- The first recall of a walk keeps the text it writes over.
- Down past the newest entry puts that text back.
- An edit of a recalled entry ends the walk, so the edited text is the next draft.

## Rejected

- Recall only from an empty box: a person with a draft can no longer look at the history at all.
- Keep the draft as a history entry: an unsent line would be offered as one that was sent.

## Consequences

- The composer holds one more string of at most the instruction bound.
- Reverse this when people are measured using Down past the newest entry to clear the box.
