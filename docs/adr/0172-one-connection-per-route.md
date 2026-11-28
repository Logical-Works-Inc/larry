---
type: ADR
title: "ADR 0172: a Larry model client keeps one connection to its route"
description: "Every completion of one model client goes through one pooled estate HTTP client, so a later call reuses the connection an earlier one opened."
resource: /docs/adr/0172-one-connection-per-route.md
tags: [larry, adr, model]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#692, larry#508, logicalworks-crates#1174, INVARIANTS.md]
---

## Status

Accepted. It keeps the address rule of ADR 0170 and the cancel of ADR 0157.

## Context

Each completion called `lgwks_std::http::post_with`, which builds a new agent.
So every call paid its own TCP and TLS handshake. A session sends many calls to
one route.

## Decision

`model::exchange::Exchanges` holds one `lgwks_std::http::Client`, built on the
first call. A `ModelClient` is one tenant, route and key, so no connection is
shared past them. An idle connection is kept 50 s. That outlasts a short command
between two calls and is under the 60 s at which common load balancers close.

The route's address rule and name lookup are set on the kept client once. A
call's own options carry none, so it stays on the pool. The library still judges
every call (`lgwks_std` INV-STD-HTTP-6).

A POST that fails on a kept connection is not sent again. It may already have
been received and billed (RFC 9112 section 9.3.1).

## Rejected

- `post_with` for each call. It opens one connection per call.
- One pool for the process. It would share sockets across tenants and keys.
- The address rule on each call's options. Two closures are two settings, so the
  library runs each such call on a one-shot connection.

## Consequences

- 100 calls on one client open 1 connection, not 100. On the Oracle box, over
  loopback plain HTTP with the test profile, medians of 5 runs: whole reply p50
  3.87 ms to 0.82 ms, p99 7.94 ms to 4.68 ms.
- The TLS handshake saving is NOT RUN: loopback has no TLS.
- A new model client opens a new connection.
- Streaming the reply is not done. The estate client has no streaming POST
  (logicalworks-crates#1174), so larry#508 stays open.

## Reverse when

A transport failure at the send or the reply head is measured on a reused
connection. Then the idle age comes down.
