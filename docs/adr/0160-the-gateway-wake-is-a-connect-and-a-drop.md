---
type: ADR
title: "ADR 0160: the gateway wake is a connect and a drop"
description: "The scripted gateway in the session sims is woken by a connection that is dropped, never shut down by hand."
resource: /docs/adr/0160-the-gateway-wake-is-a-connect-and-a-drop.md
tags: [larry, adr, tests, sim, macos]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run on Linux, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#659, INVARIANTS.md]
---

## Status

Accepted. Number 0160: open PRs #661 and #657 hold 0158 and 0159.

## Context

`StubGateway::serve_while` wakes its server thread with a connection and then
called `shutdown` on it. The server can accept that connection and close its end
first. Darwin then answers `shutdown` with `ENOTCONN`, so a run that passed
failed (larry#659). The commit gate's whole-crate run on macOS failed three
`executor::session` sims this way. Linux does not refuse the call.

## Decision

The wake-up connects and drops the socket. The drop closes it, and the accept
the server holds needs nothing more.

## Consequences

`sim_the_gateway_wake_survives_a_server_that_hung_up_first` forces the order:
the server closes, the wake-up reads that close, then returns. It passes on
Linux. Its failure on macOS before this change was not run.

Rejected: ignoring `ENOTCONN` from `shutdown`. It keeps a call that does
nothing the drop does not, and it swallows an error.

A server that no longer wakes on a closed connection reverses this.
