---
type: ADR
title: "ADR 0237: a tenant reads its receipts over HTTP"
description: How larry serve lists and reads a tenant's kept sealed reports, and what it never shows.
resource: /docs/adr/0237-a-tenant-reads-its-receipts-over-http.md
tags: [larry, adr, serve, executor, receipts, tenancy]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: journey red on the routes' absence then green; serve tests and clippy on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#836, larry#90, larry#835, ADR 0208, ADR 0228, CWE-639, CWE-203]
---

# 0237: a tenant reads its receipts over HTTP

Status: accepted, 2026-11-29 (larry#836, part 2 of larry#90).

## Context

A submit answered its sealed report once. A client could read it again only by sending the task again.

## Decision

- `GET /t/{tenant}/receipts` lists the newest 100. `POST` on the same path takes
  `{"after": next}` for the page past it. `next` is `null` on the last page. A body that is not
  an object is `400 bad_request`: a bare cursor would otherwise read the newest page for ever.
- `POST /t/{tenant}/receipts/read` takes `{"task_id"}` and answers the sealed bytes, which
  `larry verify` checks with no host. The app edge matches exact paths and drops the query string
  (READ, lgwks_bot 10.1.0 `app/serve.rs`), so the id and the place travel in the body.
- Both are asks of the submit door, on its command pool. The route writes which ask a command is,
  as its first byte, so no body a client sends chooses it.
- Each ask is counted under its route and has one `answered` line with the status its client got,
  and no second line from the door, as a submit (ADR 0231).
- The ledger's `reports` rows are the record and are queried as they are. No second table or
  index is kept, so there is nothing to rebuild and a restart loses nothing.
- The list is a keyset page over `(kept_at, task_id)`: a report kept between two pages neither
  repeats nor hides a row already owed.
- Every query names the tenant and leaves out holds. Another tenant's id, a hold, a row from
  before tenants and an id nobody ran get the same `404 no_receipt`.
- A read makes no store. A store that cannot be read is `500 host_fault`, its cause on standard
  error only.

## Consequences

- A report past ADR 0208's retention goes at the next keyed claim, and the list follows.
- A report past the edge's 1 MiB ceiling is `500 report_too_large`, as a submit answers it.
- Each ask opens the ledger, as every executor read does. The 64 command threads bound the open
  stores. A thousand callers of the door with no pool ran the box out of file descriptors; each
  was answered `500 host_fault`, never another tenant's row.
- MEASURED on the Oracle box (4 cores, shared, test profile), 10,000 asks (list, own read,
  foreign read) from 16 clients over 4 tenants, with ADR 0231's observer: p50 14.2 ms,
  p95 31.2 ms, p99 46.9 ms, 0 errors, 10.0 s wall, peak RSS of `larry serve` 37,856 KiB.
- That is about 1,000 requests a second, below the 10,000 that larry#92 must prove.
- Reverse the open per ask if larry#92's profile shows it is what holds a read back.

## Rejected

- A list table written beside each report: a second record that can disagree with the first and
  needs a rebuild path.
- The id in the path or query: the edge matches neither.
- Offset pagination: a report kept between pages shifts every later one.
- `403` for another tenant's id: it says the id exists (CWE-203).

## Falsifiers

- `tests/serve_journey/receipts.rs`
  (`two_tenants_list_and_read_only_their_own_receipts_across_a_kill`,
  `ten_thousand_receipt_requests_are_served_with_no_error`).
- `tests/serve_journey/receipt_asks.rs`
  (`a_receipt_request_the_door_cannot_read_is_refused_typed`,
  `a_receipt_ask_is_one_line_with_the_status_its_client_got`).
- `serve::submit::receipt_sim`
  (`sim_the_pages_of_a_list_hold_every_kept_report_once_newest_first`,
  `a_hold_a_row_from_before_tenants_and_a_foreign_row_are_never_shown`,
  `sim_a_thousand_asks_at_once_show_each_tenant_only_its_own`,
  `a_store_that_is_not_there_is_a_host_fault_that_says_nothing_and_makes_nothing`).
