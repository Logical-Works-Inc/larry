---
type: ADR
title: "ADR 0189: serve says what it did"
description: Why larry serve prints one line and keeps one count per refused bearer, route answer and reload, and what it does when the log reader stops.
resource: /docs/adr/0189-serve-events.md
tags: [larry, adr, serve, observability, tenant]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: events journeys red then green and the probes alternated old and new on the build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#727, larry#504, logicalworks-crates#1177, ADR 0021, ADR 0022, ADR 0040]
---

# 0189: serve says what it did

Status: accepted, 2026-11-28 (larry#727, part of larry#504).

## Context

`larry serve` printed its serving line and one line per reload. A refused key left no record, no
count could be read, and an operator could not tell a quiet host from an attacked one. The app
edge of `lgwks_bot` 10.0.3 gives an app two places to see a request: the authenticator and the
matched route. It gives no view of the answers the edge writes itself and no elapsed time.

## Decision

Metrics, owned by the operator of `larry serve`:

| Name | Unit | Alert threshold |
|---|---|---|
| `auth_refused_total` by tenant and reason | refused bearers since start | over 10 a minute for a tenant |
| `served_total` by tenant and route | requests a route answered since start | none |
| `reload_total` by result | reloads since start, by SIGHUP or by the host itself, as at a key command on Windows (ADR 0275); a retry that fails as before is not counted | any `failed` |
| `events_dropped_total` | event lines not written since start | over 0 |

- A refused bearer prints `{"event":"auth_refused","tenant","reason"}`; the reason is
  `missing_bearer`, `wrong_key` or `no_key_held`. An answered route prints
  `{"event":"served","tenant","route","status"}`. No line holds a key.
- `GET /t/{tenant}/metrics` needs that tenant's key and answers its own counts, with the host's
  reload and dropped line counts. Only a keyed tenant is counted, at most 65,536 of them, so a
  stranger's chosen name takes no memory.
- The authenticator and handlers do no I/O: each takes one short lock and queues its line. One
  named thread writes. The queue holds 4,096 event lines and 64 more places for reload lines.
- A log reader that stops reading costs event lines, which are counted, never a request, a reload
  or a stop. A stop waits 2 s for the queue, then names what it left on stderr and exits.
- Counts are in memory and start at zero with the host. Lines are the record that outlives it.

## Consequences

- The 400, 404, 405, 413, 431 and 503 answers and the request latency histogram of larry#504 were
  not here, for want of an observer on the app edge (logicalworks-crates#1177). `lgwks_bot` 10.1.0
  added one, and ADR 0231 supersedes this point.
- A reader of standard output now meets event lines between reload lines.
- MEASURED on the Oracle build box, test profile, keyed probe on a fresh connection, old and new
  binaries alternated over 6 rounds (18 readings a side, medians, load average 6 to 21): p50
  275 us before and 301 us after, p95 3.01 ms and 2.88 ms, p99 4.18 ms and 3.58 ms. Host resident
  after 1,000 requests, median of 5: 10,704 KiB.
- Reverse if the lines cost more than they are worth: measure p99 of a keyed probe at the edge's
  load with and without them, then batch the writer or shard the counts by tenant.

## Rejected

- Print from the authenticator and handlers: the edge forbids I/O there, and a stalled log reader
  would stall every request.
- Events on standard error: the error channel of a clean run stays empty.
- Count every claimed tenant name: names are chosen by whoever sends the request (CWE-770).
- Keep the counts on disk: a write on the request path, and the printed lines already outlive
  the host.
- A proxy in front of the edge to time requests: a second HTTP edge beside the estate's.

## Falsifiers

`tests/serve_journey/events.rs`
(`a_wrong_key_is_one_auth_refused_event_and_the_metrics_route_counts_it`,
`sim_every_request_is_one_event_and_one_count_for_every_seed`,
`a_stalled_log_reader_costs_counted_lines_and_never_a_request_or_the_stop`,
`a_failed_reload_is_counted_and_costs_no_counts`,
`a_killed_host_keeps_its_printed_lines_and_counts_again_from_zero`). The first fails on the old
source: the metrics route answers `404`.
