---
type: ADR
title: "ADR 0212: Larry's state tree is its owner's alone"
description: Why the executor makes and narrows each directory of its state tree to mode 0700, instead of setting a umask.
resource: /docs/adr/0212-the-state-tree-is-its-owners-alone.md
tags: [larry, adr, security, tenants]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: journeys of the shipped binary under umask 000 and over a tree of mode 0777, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#782, larry#211, CWE-732, "umask(2)", "chmod(2)"]
---

# 0212: The state tree is its owner's alone

## Status

Accepted, 2026-11-29 (larry#782, part of larry#211).

## Context

The state directory holds every tenant's work trees, journals and eval origins. The executor made it and
`ws`, `ws/<task>`, `journals` and `eval` under the process umask. Only the files of `executor.db` were
narrowed. Under umask 022 another user of the host could read a tenant's work tree, and under umask 000
could write it.

## Decision

One function, `private_tree` beside the ledger, makes a directory of the state tree. It makes each level from
the state directory down with mode 0700, and takes the group and other bits off a level that has them. It
never adds an owner bit. The ledger, the gate, both workspace builders and `larry eval` make their
directories through it.

A directory below `ws/<task>` or an eval origin keeps the mode its source gave it, because the diff a person
reviews records modes. No other user can reach it, since the path crosses a directory of mode 0700.

## Rejected

- A process umask of 077. It would also narrow the files `apply` writes into the person's folder, and it
  leaves a tree an earlier release made wider as it is.
- Narrowing only what this run creates. A tree an earlier release left open would stay open for ever.
- Walking the whole tree and changing every mode. It costs a walk on each start and rewrites the modes the
  diff reports.

## Consequences

- A state directory that was open to a group is closed to it on the next run.
- A state directory that belongs to another user and is open to others is refused, because its mode cannot
  be changed. The run stops with the typed error of the step that met it.
- `LARRY_STATE_DIR` must name a directory for Larry alone. A shared directory named there is closed to others.

## Reversal

Reverse this when a supported deployment needs a second user to read the state tree, and Secure-Authority
holds no capability that grants the same read.
