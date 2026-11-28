---
type: ADR
title: "ADR 0162: a route store past its bound is refused, never cut"
description: Why Larry refuses to read a tenant route table that holds more than 256 rows, and what the refusal tells the person.
resource: /docs/adr/0162-a-route-store-past-its-bound-is-refused.md
tags: [larry, adr, routes, storage]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: a_store_past_the_route_bound_is_refused_naming_it red then green; route tests on the build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#518, larry#475, ADR 0039]
---

# 0162: a route store past its bound is refused, never cut

Status: accepted, 2026-11-28 (larry#518). Extends ADR 0039.

## Context

A tenant may hold 256 routes and `larry route add` never writes the next one. The read
still used `LIMIT 256`. A store with more rows lost them with no word, the default among
them. The redactor reads the same table, so the key variable of a cut route was not masked.

## Decision

- The read takes at most one row past the bound, and counts the tenant's rows in the same
  statement.
- Past the bound it returns `RouteError::Overfull`: the rows held, the bound and the first
  id past it. No row and no prompt is judged first.
- `route list`, `route resolve`, a run and the redactor all read this table, so all refuse.
- `route remove` does not read the table, so the person can remove the extra rows. It
  deletes the row and its prompt in one transaction.
- `add`, `price` and `default` run the same check in their own immediate transaction,
  before the first write (larry#671). `price` reads the table back before the commit, so a
  price over a table the read refuses is not kept. A refused command changes nothing.
- `route residency` writes no route row, so it stays open past the bound.

Rejected: a read of the table before the command writes: not atomic with the write, and it
would refuse the `add` that repairs a damaged row.
Rejected: paging. Rows past the bound are damage, and every resolver would have to page.
Rejected: `TableFull`. It says an add was refused and counts nothing.

## Consequences

- A tenant with an overfull store runs nothing until it is at the bound again.
- Each refusal names one id. A store far past the bound needs one removal per extra row.
- Reverse if a tenant may ever hold more than 256 routes: page the read then.
- Falsifiers: `executor::ledger::routes::tests`
  (`sim_a_store_past_the_bound_is_refused_and_never_cut`,
  `sim_a_store_past_the_bound_refuses_every_write_and_keeps_its_bytes`,
  `a_refused_price_or_remove_leaves_the_store_as_it_was`) and `tests/route_cli_journey.rs`
  (`a_store_past_the_route_bound_is_refused_naming_it`,
  `a_store_past_the_route_bound_is_changed_by_no_refused_command`).
