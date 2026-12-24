---
type: ADR
title: "ADR 0165: a running task never holds the connection"
description: "larry mcp answers at once while tasks run on a bounded set of runners; a cancel or end of input stops them."
resource: /docs/adr/0165-a-running-task-never-holds-the-connection.md
tags: [larry, adr, mcp, executor]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run on oracle, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#506, larry#123, larry#338, /docs/adr/0008-mcp-submit-task.md]
---

## Status

Accepted. Number 0165: `main` holds up to 0162, open PRs #657, #662 and #676
hold 0159, 0163 and 0164.

## Context

`larry mcp` read one frame, ran it to the end, then read the next. A task runs a
model call and its acceptance commands for minutes, so `ping`,
`notifications/cancelled` and every other request waited behind it. Through the
shipped binary a `ping` sent during a command was answered only after the task
ended, with that command's `duration_ms` at 60,012.

## Decision

The reader answers every frame itself except a task run. Four runner threads,
owned and joined by one thread scope, take runs from a queue that holds 16 more.
A run past 20 is refused at once as `task_overloaded`, and a request id still
held is refused as `-32600`. One lock owns the writer, so every line is whole.

Each held run owns one cancellation token under its request id.
`notifications/cancelled` sets it. The executor reads it before each step and
each written file, the model call and the command wait read it while they block,
and a cancelled run seals nothing and leaves no workspace or process group.

What a cancel is owed follows the era of the request:

- Opened by `initialize`: the typed tool error `task_cancelled`. The 2025-11-25
  text says a receiver SHOULD NOT answer and a sender SHOULD ignore a late
  answer; #506 asks for a typed cancel.
- 2026-07-28: nothing more is sent for it, even when its report is already
  sealed. That revision says MUST NOT.

A queued run that is cancelled never starts. A cancel that arrives after the
last command seals the report as usual. A clone in progress is ended too, with its group (larry#963).

`notifications/progress` is sent once per finished command, only to a request
that named a `progressToken`, and never after its cancel.

End of input or a write fault cancels every held run, so the process exits
instead of working for a client that is gone, as `larry acp` does (larry#338).

## Consequences

On Oracle through the shipped binary: `ping` while a task runs, 500 samples, p50
23 us, p95 55 us, p99 121 us. A cancel reaches its `task_cancelled` result in
28 ms during a command and 50 ms during a model call. End of input with a task
running exits in 49 ms. With 20 tasks held the server holds 10,860 KiB. Those
come from the cancel journeys run alone; beside 113 other tests `ping` p99 was
3.6 ms, cancel to result 83 ms and end of input 132 ms.

A client that closes its input to say it has no more requests, and then reads
replies, now gets `task_cancelled` instead of a finished report.

Rejected: an async runtime with a `JoinSet` over `spawn_blocking`. The executor
blocks from end to end, so each task would still hold one thread, and the server
would gain a runtime to own; the thread scope already joins every spawn.
Rejected: one thread per request, which has no bound.

A seeded sim drives the reader, runners and writer with 100 requests while one
task is held, then 100 task calls at once: every reader reply keeps frame order,
a second task finishes beside the held one, and with one runner it fails. It
names the task run through `serve_with`; `larry mcp` passes `tools::run`.

A task whose work waits more than it computes, with clients that need more than
four at once, reverses the runner count: measured as `task_overloaded` replies
or a queue wait longer than the run on an idle host.
