---
type: ADR
title: A restore refuses a record its journal does not support
description: Larry's fold judges every journal record before applying it and keeps the authenticated principal of each answer.
resource: /docs/adr/0199-a-restore-refuses-a-record-its-journal-does-not-support.md
tags: [larry, adr, journal, restore, integrity, security]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: seeded forgery sims on the build boxes, 2026-11-29}
status: stable
stale_after: 2026-12-27
sources: [crates/larry-runtime/src/projection.rs, crates/larry-runtime/src/runtime/approval.rs, crates/larry-runtime/src/journal/durable.rs]
---

# ADR 0199: one fold, live and at restore

## Status

Accepted, 2026-11-29 (larry#486).

## Context

`restore` believed every record. A transition from a state the run was never in, an outcome with no
intent, a receipt for another tenant's effect and an answer from a worker nobody authenticated were
all applied (CWE-345, CWE-639). The key of ADR 0193 stops a writer without it. It does not stop a
writer that holds it, a file adopted from before it, or a runtime that writes a false record.

## Decision

- Each fold checks its record against what the earlier records support, before it changes anything.
  Live apply and restore are that one fold.
- A transition starts from the folded state. An outcome or a receipt names an effect its run
  reserved, under the reserved intent. A receipt carries the recorded run, tenant and disposition,
  once. A command fact names the run of its own event.
- One effect has one question. An answer passes the checks admission uses (`Book::answerable`,
  `Asked::offers`).
- The journal records the authenticated principal beside each answer, inside the entry the keyed
  tag covers. An answer with no principal is refused.
- An owner answer for an operation other than the dispatched one is refused before it is journaled.
- Refusals are typed (`ForgedRecord`, `ForgedAnswer`, `FoldDivergence`,
  `ReceiptAlreadyPublished`), and recovery sets such a journal aside.

## Rejected

A validator pass over the whole journal before the fold: a second implementation of the fold rules,
and the two can disagree.

## Consequences

- A command record may now carry a `principal` member. Older records read as before.
- A journal holding an answer written before this change no longer restores. No production code
  writes an `Ask` or an `Answer` today.
- Expiry and cancellation are not judged again at restore: the admission instant is not journaled.
- MEASURED (one pair, `open_work_cost`, test profile, Toronto box under load): restoring 240,000
  entries took 2.90 s before and 3.12 s after; the 180,000-entry question history took 4.64 s before
  and 6.51 s after (5.39 s in a second run), with peak RSS 581 MiB before and 626 MiB after.

## Reverse when

A restore of the largest allowed journal is slower than a host can start in. Then seal what the fold
proved so a restore verifies it in one read, and measure both.

## Proof

`sim_each_forged_record_class_is_refused_at_restore` forges 24 record classes over 2,048 seeds and
three tenants: each is refused typed, twice, with nothing applied and the file unchanged.
`sim_an_honest_journal_restores_and_restores_again` and
`sim_an_owner_answer_for_another_operation_is_never_journaled` hold the honest side.
