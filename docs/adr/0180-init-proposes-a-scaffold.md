---
type: ADR
title: "ADR 0180: /init proposes a scaffold as a diff"
description: "/init reads a folder with no model call and proposes its AGENTS.md as a diff that lands only through the review path."
resource: /docs/adr/0180-init-proposes-a-scaffold.md
tags: [larry, adr, tui, init]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#684, larry#704, larry#263, larry#243, INVARIANTS.md]
---

## Status

Accepted. It is part 1 of larry#263.

## Context

A first-time user has no `AGENTS.md`, so every task starts with the model
guessing about the folder. The file lands in the person's own folder, which a
hostile repository can shape with a linked or ignored `AGENTS.md`.

## Decision

`/init` is one gated, sealed run that needs `file.read` and `file.write`. It
calls no model and runs no command of the folder.

- Languages come from the files git tracks, or from every file outside a
  repository.
- A linked, ignored, oversize or non-text `AGENTS.md` is refused by name. It is
  read to 262,144 bytes at most.
- An `AGENTS.md` that exists keeps every byte and gains only the sections it
  lacks.
- The change is written in a snapshot and lands only through the larry#243
  review: the person's yes, then `git apply` of the digest-checked diff.
- The line the person needs is told after the snapshot is removed, so a fault
  of that removal (ADR 0169) does not replace it.

larry#705 adds the build and test commands from the folder's manifests.

## Rejected

- Write the file in the folder and let the person revert it. The folder would
  change before the person agreed.
- Ask the model to draft it. It costs a call, differs from run to run and
  sends the folder off the machine before the person has any instructions.
- Overwrite an existing file with a fresh scaffold. It destroys what the person
  wrote.

## Consequences

- The scaffold names the languages and nothing about the code's design.
- The run copies the folder, so its time grows with the folder.

## Reverse when

`/init` to the review passes 2 s at p99 on a folder of 1,000 files, or people
reject more proposals than they accept. Then the copy or the scaffold changes.
