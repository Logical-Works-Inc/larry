---
type: ADR
title: "ADR 0231: serve counts every answer"
description: Why larry serve counts and times each answer the app edge writes through App::observe, what it prints for one, and what a tenant reads.
resource: /docs/adr/0231-serve-counts-every-answer.md
tags: [larry, adr, serve, observability, tenant]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: events journey red then green and old and new binaries alternated under the 10000 request load on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#504, larry#727, larry#835, logicalworks-crates#1177, ADR 0021, ADR 0189, ADR 0228]
---

# 0231: serve counts every answer

Status: accepted, 2026-11-29 (larry#504). Supersedes the first consequence of ADR 0189.

## Context

ADR 0189 counts what the authenticator and the three Larry routes see. The edge writes other
answers itself (400, 404, 405, 413 and more), and they left no line, no count and no time.
`lgwks_bot` 10.1.0 added `App::observe`: one call for each answer the edge writes, on a thread of
its own, with the verb, the matched route's path, the status, the admitted tenant, the body bytes,
the elapsed time and the count of answers it dropped.

## Decision

The observer feeds the one registry of ADR 0189. Metrics added, owned by the operator of
`larry serve`:

| Name | Unit | Alert threshold |
|---|---|---|
| `requests_total` by route and status | answers the edge wrote since start | 5xx over 1 in 100 for 5 minutes |
| `request_seconds` | seconds from request head to answer: buckets, p50, p95, p99 | p99 over 0.5 for 5 minutes |
| `answers_missed_total` | answers the edge's queue of 4,096 dropped unheard | over 0 |

- The route label is a Larry route's own path, else `unmatched`. A request path is never a label.
- The histogram has 16 fixed bounds from 100 us to 10 s. A percentile is the upper bound of the
  bucket its nearest rank falls in, and is `null` past the last bound.
- An answer that no other line names prints `{"event":"answered","method","route","status",`
  `"tenant","bytes","elapsed_us"}`. A 401 already has `auth_refused` and an admitted 200 has
  `served`, so each request is still one line.
- A task submit (ADR 0228) has the label `/tasks` and only the `answered` line, with the status
  the client got. Its door still counts `served_total` and prints no line, because the edge
  answers some submits itself (400, 413, 503, 504) and only the observer sees that status.
- The host totals print as one `request_totals` line on each reload and at the stop, in the room
  kept for reload lines.
- `GET /t/{tenant}/metrics` adds `requests_total` and `request_seconds` for the answers the edge
  admitted that tenant for, and the host's `answers_missed_total`.
- The observer takes one short lock, counts and queues. It does no I/O.

## Consequences

- A caller can hold its answer before the observer has counted it, so a count read at once may
  not hold the newest answer.
- The edge names its liveness path and a tenant's health route both `/healthz`, so the host
  totals count them together. A tenant's counts hold only its own.
- Journeys drive 200, 400, 401, 403, 404, 405, 413 and 415. A 431, a 503 or a 504 goes through the
  same call and is NOT RUN.
- A submit the edge gave up on after 300 s is one line with 504. The run ends later with no line:
  `served_total` counts it and its report is kept for a retry.
- MEASURED on the Toronto build box, test profile, 10,000 requests and 32 clients a column, 0
  errors, old and new binaries alternated in ABBA order, 8 runs a side, medians, load average
  7 to 15:

| Column | p50 old, new | p95 old, new | p99 old, new |
|---|---|---|---|
| plaintext, a connection each | 2.83 ms, 2.78 ms | 12.03 ms, 13.55 ms | 21.56 ms, 23.56 ms |
| TLS, a handshake each | 15.32 ms, 18.34 ms | 47.72 ms, 55.57 ms | 68.84 ms, 92.44 ms |
| TLS, kept alive | 2.41 ms, 1.93 ms | 10.51 ms, 7.43 ms | 19.50 ms, 13.00 ms |

- The spread is wider than the differences: handshake p99 ran 41 to 98 ms old and 57 to 132 ms
  new, and the new binary was the higher of an adjacent pair in 4 of 8 pairs. No cost is shown
  and none is ruled out below that spread.
- Host peak resident, median: plaintext 18,452 kB old and 18,800 kB new, TLS 21,180 kB and
  21,430 kB. The test profile binary grew 61,072 bytes. No crate is added: `cargo tree -e normal`
  lists 218 lines before and after. Cold build time under equal load is UNKNOWN.
- Reverse if an alternated run on a quiet box shows the kept alive p99 above the old spread; the
  `answered` line goes first and the counts stay.

## Rejected

- Time only the Larry handlers: it misses every answer the edge writes itself.
- A second registry, or a proxy in front of the edge: two owners of one count, or a second HTTP
  edge beside the estate's.
- The request path as a label: a stranger would choose the labels (CWE-770) and a path would
  reach the log (CWE-532).
- A line for every answer: two lines for each request that already has one.
- The door's line for a submit: it cannot say a status the edge wrote, and a refused submit
  would then have two lines.
- Percentiles from kept samples: memory grows with the requests served.

## Falsifiers

`tests/serve_journey/events.rs`
(`a_not_found_an_oversize_body_and_a_wrong_key_are_each_one_counted_answer`,
`sim_every_request_is_one_event_and_one_count_for_every_seed`), `serve::requests::tests`
(`sim_the_histogram_is_the_reference_over_the_samples_for_every_seed`,
`no_answer_and_a_slow_one_have_no_percentile`), `tests/serve_journey/submit_lines.rs`
(`a_submitted_task_is_one_line_and_one_count_under_its_route`) and the lines read at the end of
`a_submission_the_door_refuses_writes_nothing`. The first fails on the old source: the host
prints no line for the 404.
