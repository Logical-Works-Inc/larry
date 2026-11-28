---
type: ADR
title: "ADR 0168: Larry tells a secondary fault as one typed event on a channel the settings own"
description: A fault found beside a primary outcome is never dropped and never replaces it; the host that owns the run takes it, else it is one JSON line on standard error.
resource: /docs/adr/0168-a-secondary-fault-is-one-typed-event.md
tags: [larry, adr, executor, observability, multi-tenant, faults]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#515]
---
# ADR 0168: a secondary fault is one typed event

## Status

Accepted. 0168 follows 0167 on main; open pull requests hold 0163, 0164 and 0165.

## Context

Six paths lost a fault. A run lock or journal that could not be removed after a failed task was
dropped, because the task's own failure was the answer. A clock before the epoch gave a lease end
of zero, so the run was refused as `authority_expired`. A destroyed work tree handed off as "no
change" and told nobody. Stranded and kept workspaces went to standard error with the write result
dropped, counted once for the whole process across every state directory. An MCP reply that could
not be encoded became the fallback reply with no cause.

## Decision

- `faults::Faults` is a value for one state directory. `Settings` owns it and each fault site
  takes it. An event is a closed `Fault` and the state directory it happened in.
- A host claims it with `Settings::hosted_by`. The TUI does, so a fault is a message in its frame
  and not text painted over it. An unclaimed event, or one the host refuses, is one JSON line on
  standard error. A line that cannot be written is counted, and the next line carries the count.
- Stranded trees are counted on the channel, so each state directory has its own count.
- The primary outcome never changes for a secondary fault. A failed task keeps its own error.
- A destroyed work tree is not a secondary fault of a good run: the session ends `Failed`, the
  person is told the tree is gone and that their folder is unchanged, and the event is raised.
- `lease_end` returns `RuntimeError::ClockBeforeEpoch`. The issue named `ClockOutOfRange`, whose
  message says "after the Unix epoch" and would be false for this clock.

## Consequences

- A person and an operator can tell one cleanup fault from the failure it sits beside.
- A new host gets standard error until it claims the channel.
- Rejected: a process-global registry keyed by state directory. It is mutable state that every
  tenant in the process shares.
- Rejected: members of `ExecError`. A drop, a sweep and a start-up recovery have no caller to
  return an error to.
- Reversed if a fault must outlive its process: it then belongs in the ledger of the state
  directory, and a read of that table after a kill would show the need.
