---
type: ADR
title: "ADR 0244: A session checkpoints every step in the ledger"
description: Why a session writes one ledger row before every step, what it holds, and why a refused write never stops the session.
resource: /docs/adr/0244-a-session-checkpoints-every-step-in-the-ledger.md
tags: [larry, adr, session, checkpoint, resume]
generated: {by: claude-code, at: 2026-12-01}
verified: {by: claude-code, method: sim_a_halt_at_every_step_leaves_that_steps_checkpoint red then green, the kill -9 journey of larry run, 2026-12-01}
status: accepted
stale_after: 2027-06-01
sources: [larry#886, larry#302, ADR 0240, ADR 0241, "POSIX signal.h: SIGKILL cannot be caught"]
---

# 0244: A session checkpoints every step in the ledger

Status: accepted, 2026-12-01 (larry#886, part 1 of larry#302).

## Context

A session killed, cut off or stopped at its turn limit loses everything: the conversation,
the pinned facts and the steps that ran. Resume (larry#887) needs that state on disk, written
before the kill, since SIGKILL runs no handler.

## Decision

- Before every step, at the top of the loop, a session upserts one row in the ledger table
  `session_checkpoints` (step 22): tenant, task id, steps run, the copy's base commit, the
  copy's git tree (`git add -A` then `git write-tree`), and the state as JSON: the step counts
  and records, the run of refused replies, the model calls, and the whole conversation with
  its pinned facts (`compact_checkpoint.rs`).
- A tenant holds at most 1,024 rows; a new session past that lets the oldest go in the same
  transaction, ordered by a per-tenant counter, not a clock. A state holds at most 16 MiB.
- A refused write is the secondary fault `checkpoint_unwritten`, and the session goes on.
  The row before it stays the one a resume finds.
- `larry task` lists the tenant's rows; `larry task <id>` shows one whole.

## Consequences

- A kill -9 keeps every step that finished before the ask it was killed at
  (`headless_run.rs`). Each step costs one JSON encode, one SQLite write and one
  `write-tree` in the copy.
- The row holds what the model was shown, already redacted, under the ledger's owner-only mode.

## Rejected

- A file per checkpoint under the state directory: state that outlives a run lives in the
  database, and files need their own sweep, bound and tenant scoping.
- Stopping the session on a refused checkpoint: the person's session is still correct, and
  a lost checkpoint costs only a resume point. Reversed if a resume ever has to trust a row
  that a refused write left behind.
