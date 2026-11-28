---
type: ADR
title: "ADR 0170: a remote door judges every address a stored route dials"
description: "An MCP or ACP model call on a stored route is refused typed before a socket opens when the route host answers an address that is not public, DNS rebinding included."
resource: /docs/adr/0170-a-remote-door-judges-every-dialled-address.md
tags: [larry, adr, model, route, ssrf]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#510, larry#627, logicalworks-crates#1170, INVARIANTS.md]
---

## Status

Accepted. It extends ADR 0150, which read the host as written.

## Context

A public-looking name can answer `169.254.169.254` or `127.0.0.1`, and a second
lookup can answer differently from the first (DNS rebinding, CWE-918).
`lgwks_std` 5.1.0 adds `Options::address_rule` and `Options::lookup`
(logicalworks-crates#1170). It resolves once for each request and dials only
that answer.

## Decision

`Settings::model_config` marks the client of a remote door's stored route. That
client sets `address_rule` to `model::route_transport::is_public_address`, the
same rule ADR 0150 reads for the written host. One answer that is not public
refuses the call with `RouteError::ResolvesPrivate`. The message names the host
and never the address. The call is not retried and its budget hold is released.

The local door and the operator's `env` route are not judged.

`LARRY_MODEL_RESOLVE` is comma-separated `host=address` pairs, at most 64. It
answers names in place of the system resolver, and a name it lacks does not
resolve. It is read from the process environment only, applies to `https`
routes only, and its answers are judged like any other. It lets the shipped
binary be driven with seeded answers.

## Rejected

- Resolve the name first, then send. The client resolves again, so a second
  answer passes.
- A direct `ureq` edge for its resolver. `rust-guard` refuses it, and the estate
  owner now has the seam.
- Dial only the public answers of a mixed set. A name that answers inward would
  keep a way through.

## Consequences

- A judged call takes no proxy, because a proxy resolves the name itself. A
  remote door whose host can reach a gateway only through a proxy cannot use a
  stored route. The `env` route still takes the proxy.
- The system resolver path keeps its first 16 answers. The rest are neither
  judged nor dialled.
- A plaintext route is never answered by the table, so it stays on this host.
- `lgwks_std` raises the `ureq` floor to 3.5.2. No crate is added.

## Reverse when

The Director names a private gateway or a proxy that a remote door must reach.
Then the tenant record, not the process, would name it.
