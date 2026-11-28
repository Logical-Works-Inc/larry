---
type: ADR
title: "ADR 0157: a command waits for its record"
description: "A command starts held behind a shell gate and is released only after its process group is in the ledger."
resource: /docs/adr/0157-a-command-waits-for-its-record.md
tags: [larry, adr, executor, ledger, kill]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#645, larry#590, INVARIANTS.md]
---

## Status

Accepted. Number 0157: `main` holds 0156. Replaces the open window ADR 0042 measured.

## Context

The ledger row names the process group the next start reaps. It was written after
the spawn, so a kill -9 between the two left a command running with no row. ADR
0042 measured that window: p50 4.40 ms, p99 14.25 ms, max 26.01 ms.

## Decision

The child starts as `/bin/dash` (else `/bin/sh`), which reads one line on its
standard input and execs the command only if the line is `go`. The executor
writes the line after the row. If it dies first, the pipe closes and nothing
runs. The command's own input is `/dev/null` and it gets the same environment.
A child that cannot be identified, recorded or released is killed with its group.

The estate holds this rule (`lgwks_bot` INV-BOT-176), but its supervisor returns
no output stream. The gap is Logical-Works-Inc/logicalworks-crates#1172.

Rejected: an intent row before the spawn and a marker the next start scans for.
macOS has no safe reader of another process's environment, a child that drops the
marker escapes, and a wrong match signals a stranger.
Rejected: the estate supervisor as it is. It returns no output stream and waits
on a wall clock, so the live pane and the injected clock would be lost.
Rejected: a Linux only parent death signal. It does not cover macOS, and it does
not reach the command's own children.

## Consequences

Linux, debug build, 30 samples a run, one box: a plain command run was p50 11 and
12 ms before and 14 to 18 ms after. The gate shell alone adds about 1 ms (500
launches, three times). The rest is the identity read and the row now coming
before the command starts (ESTIMATE, from the window ADR 0042 measured). Added
latency on macOS is NOT RUN.

A release that fails leaves the row of a dead group, which the next reap drops.

The estate giving a caller that owns its spawn a gate with an output stream
(logicalworks-crates#1172) reverses the shell here. So does a same box A/B where
the gate shell alone adds more than 5 ms at p50.
