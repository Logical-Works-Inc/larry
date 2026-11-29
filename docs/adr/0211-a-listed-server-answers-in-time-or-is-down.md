---
type: ADR
title: "ADR 0211: a listed server answers in time or is down"
description: /mcp starts each stored server behind the start gate, bounds what it may cost, and lists one that does not answer as down.
resource: /docs/adr/0211-a-listed-server-answers-in-time-or-is-down.md
tags: [larry, adr, mcp, executor, tui]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-29}
status: accepted
stale_after: 2027-05-28
sources: [larry#685, MCP 2025-11-25 Lifecycle and stdio, MCP 2026-07-28]
---
# ADR 0211: a listed server answers in time or is down

## Status

Accepted. Follows ADR 0200.

## Context

larry#685 asks `/mcp` to list each configured server and its tools, with a hung server shown
as down and the frame never held. A stored server is a program. It can say nothing, say
anything without end, start children, or read what it inherits.

## Decision

- The listing runs off the frame's loop, one thread a server, at most 16. Leaving `larry`
  cancels it and joins it.
- Each server starts behind the start gate of a command, with its standard input kept. Its
  process group is a ledger row of the tenant under a run lock, and is killed once the
  server is heard. A listing first reaps the rows a killed listing left.
- It gets PATH, HOME and LANG alone and starts in the person's home, never the folder Larry
  works in. Its standard error is dropped. It is not confined: it runs with the person's
  authority, which is what `larry mcp add` asked for (ADR 0200).
- It starts under the tenant's one command-limits row, rlimits and, where delegated, a cgroup
  (ADR 0181). A damaged row starts no server.
- Once heard, the leader is killed and reaped, and only then is its group signalled and
  awaited. Darwin refuses a group of zombies with `EPERM`: signalled first, ending a server
  that had exited MEASURED 5.04 s on macOS, the whole group bound.
- Bounds a server: 10 s, 64 lines of at most 1 MiB, 8 `tools/list` pages, a 512 byte cursor,
  256 tools and 128 characters a name. Past a count the row says there are more.
- `initialize` of 2025-11-25 comes first. A server that refuses it is asked once the
  stateless way of 2026-07-28.
- The rows are session lines: each is made safe and saved with the session.

## Consequences

- One hung server makes the whole listing take its 10 s: MEASURED 10,070 ms on Oracle with
  one hung and two healthy servers.
- Rejected: asking on the frame's thread. A hung server would hold every key for 10 s.
- Rejected: a plain `Command` outside the gate and the ledger. A `kill -9` would then leave
  the server running with nothing that knows its group.
- Rejected: confining a server as a command is confined. A server exists to reach files and
  services the person names, which the copy of the folder does not hold.
- Rejected: rows as each server answers. The order would change from one run to the next.
- Reversed if a healthy server a person runs is measured to need more than 10 s to list: the
  bound then becomes a stored value of that server.
