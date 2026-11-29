---
type: ADR
title: "ADR 0192: larry serve ends TLS itself"
description: Why larry serve takes a certificate and key and ends TLS in the process with rustls, in front of the unchanged estate edge, until the edge serves TLS.
resource: /docs/adr/0192-serve-terminates-tls-in-process.md
tags: [larry, adr, serve, tls, rustls, bearer-key]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: tests/serve_journey.rs and src/serve/sim_front.rs run on Oracle, cold build and crate count on Toronto, 2026-11-28}
status: accepted
stale_after: 2027-02-28
sources: [larry#505, larry#728, logicalworks-crates#1042, logicalworks-crates#1179, docs/adr/0188-plaintext-is-served-on-loopback-only.md]
---

# 0192: larry serve ends TLS itself

Status: accepted, 2026-11-28 (larry#505)

## Context

A bearer token is sent only over TLS (RFC 6750 section 5.3). ADR 0188 left `larry serve` on loopback only,
because no estate owner serves inbound TLS: `App::serve` in `lgwks_bot` 10.0.3 takes a plain
`std::net::TcpListener` (crates#1042), and `lgwks_deps` 8.0.0 `tls-ring` installs a provider and re-exports no
`rustls` item (crates#1179). larry#505 is P0.

## Decision

- `LARRY_SERVE_TLS_CERT` and `LARRY_SERVE_TLS_KEY` name a PEM certificate chain and key. Both or neither.
  Each is read once at start: a regular file of at most 262,144 bytes, opened without blocking, links
  followed. A file that is missing, unreadable, not PEM, or a pair that does not match is one typed line and
  exit 1. No refusal quotes a byte of either file.
- With them the port speaks TLS only (1.2 and 1.3, ALPN `http/1.1`), on any address. Without them the bind is
  loopback only, as ADR 0188 decided.
- The edge is unchanged. It listens on a loopback port the system picks; a front in `src/serve/front.rs` takes
  the public port, ends TLS and carries the bytes both ways. The edge keeps the routes, the keys and the limits.
- The front holds at most 256 connections. Each ends within 10 s of an unfinished handshake, 30 s of a request
  with no answer, or 60 s with no byte moved. A stop drains for 5 s and prints one line counting how
  connections ended.
- `rustls` =0.23.46 with `ring` is a direct edge citing crates#1179, the TLS half of crates#1042.

Rejected:
- A reverse proxy. The bearer key leaves Larry in clear, and a second hop owns the refusal.
- Waiting for crates#1042. A P0 stays open.
- `tokio-rustls`. A second new crate for what the front does over `rustls`'s own buffers.
- A second HTTP server that takes TLS. A second owner for routes and limits.
- `lgwks_deps` `tls-ring` alone. It re-exports no server type, and it adds an HTTP client.

## Measurements

| | Before | After |
|---|---|---|
| `cargo tree -e normal` unique crates, `larry-demo` | 174 | 174 (`ureq` already pulls `rustls`) |
| `larry` binary, dev profile | 20,453,552 bytes | 21,086,040 bytes |
| cold `cargo build --bins`, no cache, Toronto 8 cores | 505 s at load 18 | 198.7 s at load 14 to 22 |

The two cold builds ran under different loads, so their times do not compare.

10,000 probes per row, 32 clients, 0 errors, Oracle, 4 cores shared with other builds:

| Load | p50 | p95 | p99 | Host peak RSS |
|---|---|---|---|---|
| plaintext on loopback, a connection each | 4.6 ms | 8.8 ms | 12.0 ms | 13.4 MB |
| TLS, a full handshake each | 39.5 ms | 67.2 ms | 81.3 ms | 16.5 MB |
| TLS, connection kept | 3.3 ms | 7.0 ms | 10.8 ms | 16.5 MB |

A full handshake cost the host 0.8 ms of CPU (7.75 s of user and system time for 10,000, at load average 10);
the latency of that row is the wait for a core.

## Consequences

- A process on the same host can reach the edge's loopback port in plaintext, as it can in loopback mode. It
  still needs a tenant key.
- A new certificate is read at the next start.
- The edge sees the front's address, not the client's. Nothing reads the peer address today.
- Reversed by: `App` serving TLS (crates#1042). Then the front and the `rustls` edge are deleted. Measure then
  p50, p95, p99 and peak RSS of the same 10,000 TLS requests against the table above.
