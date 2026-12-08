---
type: ADR
title: "ADR 0264: the estate ends larry serve's TLS"
description: Why larry serve's TLS moves from a front and a direct rustls edge onto lgwks_bot 11's App::serve_tls, and the numbers before and after.
resource: /docs/adr/0264-the-estate-terminates-serve-tls.md
tags: [larry, adr, serve, tls, lgwks-bot, dependencies]
generated: {by: claude-code, at: 2026-12-08}
verified: {by: claude-code, method: serve_journey tls and non-loopback tests, cargo tree and timed fresh-target builds on Oracle, 2026-12-08}
status: accepted
stale_after: 2027-03-08
sources: [larry#930, larry#505, larry#932, logicalworks-crates#1042, logicalworks-crates#1179, docs/adr/0192-serve-terminates-tls-in-process.md]
---

# 0264: the estate ends larry serve's TLS

Status: accepted by the Director, 2026-12-08 (larry#930). Supersedes ADR 0192.
Approved-By: AskUserQuestion d47124da-eb64-4dab-8432-2ff044a424eb/toolu_01AN2WKqqwnqAMarkXBgLU27
Director answer: "Accept (Recommended)"

## Context

ADR 0192 kept TLS in Larry because no estate owner served it: `lgwks_bot` 10 took a plain
`TcpListener`, `lgwks_std` served TLS only as a client, and `lgwks_deps` re-exported no `rustls`
server type. larry#505 therefore carried a front over a loopback edge, a direct `rustls` edge
cited to logicalworks-crates#1179, and per-connection limits of its own. ADR 0192 named the
reversal: when `App` serves TLS, the front and the `rustls` edge are deleted.

`lgwks_bot` 11.0.0 now ships `App::serve_tls`, `Tls::from_pem` and `TlsRefusal` behind `tls`
(crates#1042, the estate's ADR 0107), and #1179 closed on that release. The estate handshakes at
most 1,024 connections at once, each within 10 s, over TLS 1.2 and 1.3 with `http/1.1` by ALPN.

## Decision

- `LARRY_SERVE_TLS_CERT` and `LARRY_SERVE_TLS_KEY` keep their meaning: both or neither, read once
  at start, each a regular file of at most 262,144 bytes opened without blocking, links followed.
- Larry reads the bytes, and `Tls::from_pem` builds the settings. A refused chain, key or pair is
  `ServeError::TlsRefused` carrying the estate's `TlsRefusal`: one typed line and exit 1, quoting
  no byte of either file.
- With a certificate `larry serve` calls `App::serve_tls` on the bound listener; without one it
  calls `App::serve` and stays loopback only (ADR 0188).
- The front, its seeded simulation, its per-connection tally, the `ServerConfig` build and the
  direct `rustls` edge leave, with their `contract/APPROVED.toml` row and cargo-sweep owner line.
- The estate crates lock at their newest releases: `lgwks_bot` 11.0.0, `lgwks_std` 6.0.0,
  `lgwks_ast` 6.1.2, `lgwks_deps` 9.2.0 and `lgwks_macros` 2.1.5 (larry#932 landed the bump).

Rejected:
- Keep the front over the direct `rustls` edge: a second TLS owner, two edges to audit, and a
  server type the estate already owns and tests.
- A TLS reverse proxy: the bearer key leaves Larry in clear, and a second hop owns the refusal.
- Keep `rustls` as a dev-only edge for the test client: `cargo tree -i rustls` would still show a
  root edge, and the register would owe it a row; the storefront's `tokio_rustls` re-export serves
  the test client instead.

## What the frontier does

Microsoft terminates at Kestrel in process, fed a certificate from a secret store, with HTTP/2 and
HTTP/3 beside HTTP/1.1 and per-connection limits in the server. AWS and Azure put TLS on a load
balancer in front of the app, and Caddy and nginx terminate at the edge. Larry keeps its matching
comparison on the same box and workload: 10,000 keyed probes over TLS against the plaintext column,
p50, p95, p99 and peak RSS, printed by `tests/serve_journey/tls.rs`. It replaces the Copilot and
Agent 365 gateway hop, so the estate edge, not a vendor, owns the session.

## Measurements

| | Before (main, #931, direct edge) | After |
|---|---|---|
| unique crates, `cargo tree -e normal --prefix none \| sort -u` | 224 at 1789fd18 | 185 |
| the direct edge's own crate cost | 0 (ureq already pulled `rustls`) | 0 |
| fresh-target `cargo build --bins --locked`, Oracle, shared rustc cache | 65.08 s, peak 1,193,460 KiB | 46.47 s, peak 1,181,464 KiB |

The two builds ran at different loads on a shared box (a repeat before build took 25.58 s), so their
walls do not compare; the crate count is the change's own measure. 224 is 1789fd18 before the
estate bump; the 39 fewer lines come from the bump's dropped third-party ECS, and removing the
direct `rustls` edge changes the count by zero, as ADR 0192 measured before and after too.

10,000 keyed probes, 32 clients, 0 errors, Oracle, `tests/serve_journey/tls.rs`:

| Load | p50 | p95 | p99 | Host peak RSS |
|---|---|---|---|---|
| plaintext on loopback, a connection each | 1.91 ms | 4.39 ms | 6.38 ms | 16,188 kB |
| TLS, a full handshake each | 10.16 ms | 15.27 ms | 17.67 ms | 17,060 kB |
| TLS, connection kept | 0.78 ms | 1.40 ms | 2.19 ms | 17,060 kB |

## Consequences

- The estate owns the session, its bounds and its refusals; Larry owns the certificate and key
  files, the address, the routes, the keys and the stop.
- The per-connection tally line at the stop is gone with the front; the host still prints its
  request totals on each reload and at the stop.
- `lgwks_bot`'s `tls` feature compiles `tokio-rustls`, so `rustls` stays in the lock through
  `lgwks_bot` and `lgwks_std`'s HTTP client, never as a direct edge.
- Reversed by: a measured need for HTTP/2 or HTTP/3 on the public port, which the estate edge
  would add first.
