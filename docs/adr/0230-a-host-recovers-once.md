---
type: ADR
title: "ADR 0230: a host recovers once"
description: Why the workspace sweep and the journal recovery run at a host's first start and not before every task.
resource: /docs/adr/0230-a-host-recovers-once.md
tags: [larry, adr, executor, recovery, performance]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the count sim red then green; 1262 lib and executor journey tests and the printed cost on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#500, larry#75, larry#834]
---

# 0230: a host recovers once

Status: accepted, 2026-11-29 (larry#500).

## Context

Every `execute` swept every workspace and recovered up to 1,024 journals before its task. A
long-lived host (MCP, ACP, a terminal, `larry eval`) paid for the same leftovers at every task, so
a task's start grew with leftover state.

## Decision

- A host's settings hold one flag, shared by every clone. The first start sweeps and recovers while
  it holds the flag. Later starts of that host do neither. A start that fails leaves the flag unset.
- Every start still reaps recorded process groups and undoes cut patches: each is one store read,
  and a patch must be undone before new work reads its folder.
- A keyed run on a started host settles its own run's journal under its run lock before it reads
  the evidence, so a journal a dead sibling left still answers the retry and the body never runs
  again.
- `larry exec` is one host per task, so it keeps the order it had.

## Consequences

- MEASURED on the Oracle box, test profile, one host, 64 later starts, 1,024 kept journals: p50
  4.80 ms, p95 5.35 ms, p99 6.42 ms and peak RSS 33,928 KiB before; p50 0.73 ms, p95 3.77 ms, p99
  3.85 ms and 14,216 KiB after. With none: p50 0.75 ms before, 0.73 ms after. A second run after,
  under load, gave p50 1.68 ms with none and 1.50 ms with 1,024.
- A host's first start still pays for its leftovers.
- A journal a sibling leaves, or one kept for a passing fault, waits for the next host start. A
  `larry exec` on the same state directory is one.
- Reverse when a long-lived host must settle a sibling's leftovers while it lives.

## Rejected

- Recovery on a detached thread: it races the first task for the journal locks and outlives a
  one-shot `larry exec`.
- A bounded batch before each task: every task still pays for leftover state.

## Falsifiers

- `executor::sim_secondary` (`sim_a_host_recovers_leftovers_once_and_later_starts_read_none`,
  `sim_a_keyed_retry_on_a_running_host_answers_from_a_sibling_journal`,
  `a_start_with_leftovers_prints_its_percentiles`).
