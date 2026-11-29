---
type: ADR
title: "ADR 0188: larry serve serves plaintext on loopback only"
description: Why the LARRY_SERVE_PLAINTEXT opt-in is removed, so larry serve refuses every non-loopback bind until the edge has TLS.
resource: /docs/adr/0188-plaintext-is-served-on-loopback-only.md
tags: [larry, adr, serve, plaintext, tls, bearer-key, loopback]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: tests/serve_journey.rs, tests/sim_serve_hostile.rs, tests/cli_help_journey.rs and src/serve.rs run on Oracle, 2026-11-28}
status: accepted
stale_after: 2027-02-28
sources: [larry#728, larry#505, larry#475, logicalworks-crates#1042, docs/adr/0040-serve-bind-revoke-and-key-cap.md]
---

# 0188: larry serve serves plaintext on loopback only

Status: accepted, 2026-11-28 (larry#728, part of larry#505). ADR 0192 adds TLS the same day: with a
certificate any address is served, over TLS only; without one this bind rule stands.

## Context

ADR 0040 refused a non-loopback bind unless `LARRY_SERVE_PLAINTEXT=1`. That variable was the only way off
loopback, so every non-loopback deployment sent bearer keys in clear (CWE-319; RFC 6750 section 5.3 requires
TLS for a bearer token). No estate owner serves inbound TLS (READ, 2026-11-28):

- `lgwks_bot` 10.0.3: `App::serve` takes a plain `std::net::TcpListener`. logicalworks-crates#1042 is open.
- `lgwks_std` 5.1.0: its TLS is for the HTTP client only.
- `lgwks_deps` 8.0.0: `tls-ring` installs a provider and re-exports no `rustls` item.
- `loco-rs` 1.3.1: no feature serves TLS (`redis_tls` is for its Redis client).
- Estate doctrine (logicalworks-crates `docs/dependency-doctrine-gaps.md`): inbound TLS terminates at the
  OS reverse proxy.

## Decision

- `larry serve` binds a loopback address only. Any other address is refused with `ServeError::Plaintext`,
  naming the address, exit 1, before anything binds. `0.0.0.0`, `[::]` and an IPv4-mapped address are not
  loopback.
- `LARRY_SERVE_PLAINTEXT` is not read. `ServeError::PlaintextFlag` is removed. No setting opens the bind.
- This supersedes the bind rule of ADR 0040. Its revoke, reload, cap and unknown-tenant rules stand.

Rejected:
- Keeping the opt-in with a warning. The key still leaves the host in clear.
- TLS in Larry. It needs a new direct `rustls` edge, a TLS accept loop of Larry's and a forwarder into the
  edge, because the edge takes a plain listener. That is a second serving stack beside the owner.
- Refusing a start because the old variable is set. A loopback host with a stale variable is safe.

## Consequences

- Another machine reaches `larry serve` only through a TLS terminator that shares its loopback (a proxy on
  the host, or a sidecar in the same network namespace). A published container port or a probe on a pod
  address does not reach a loopback bind.
- A deployment that set the opt-in on a non-loopback address is refused at start with the reason.
- larry#505 stays open: TLS in the process waits on logicalworks-crates#1042. Its proof, a `curl --cacert`
  journey on `0.0.0.0`, and the TLS load test are NOT RUN.
- Reversed by: the edge terminating TLS, at which point a non-loopback bind with a certificate is admitted.
  Measure then: p50, p95, p99 and peak RSS of 10,000 TLS requests.
