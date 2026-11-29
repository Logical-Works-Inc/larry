---
type: ADR
title: "ADR 0229: a keyed run id declares version 8"
description: How a run id derived from an idempotency key states its UUID version, and how a key survives the upgrade.
resource: /docs/adr/0229-a-keyed-run-id-declares-version-eight.md
tags: [larry, adr, executor, identity, idempotency, uuid]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the version journey red on the source of main, then green with the identity sim and the upgrade journey on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#497, larry#182, RFC 9562]
---

# 0229: a keyed run id declares version 8

Status: accepted, 2026-11-29 (larry#497).

## Context

The invariant said that a run id is a UUID version 7 text. A keyed run id was the first 16 bytes of a
digest, with no version and no variant bits. Most such values state no version at all.

## Decision

- A keyed run id is a UUID version 8 value. RFC 9562 section 5.8 gives version 8 to a value that an
  application derives by its own rule. The version and variant bits are set. The other 122 bits stay.
- A run id for a task with no key stays version 7.
- A key outlives the binary. If a report row, a journal or recovery evidence stands under the id that
  an earlier build used, the retry keeps that id. When nothing stands under it, the key gets the new id.
- The earlier id is not rewritten. A journal is tagged under a key for its own id, so a rename
  would refuse it.

## Consequences

- An upgrade does not run a keyed body a second time.
- Each keyed run does one more read of the report table and three stats of the journal directory.
- A key with evidence from an earlier build keeps an id with no version while the evidence stays.
  A report row stays for its tenant's retention window. A recovered journal stays until larry#502
  gives it a bound.
- Reverse when no state directory can hold evidence from an earlier build: remove the second lookup.

## Rejected

- A stored map from each key to a fresh version 7 id: each retry would depend on a second table, and
  a lost store would lose the map. A derived id needs no store.
- New bits with no second lookup: each key from before the upgrade would run its body again.

## Falsifiers

- `tests/executor_idempotency_journey/run_id.rs`
  (`a_keyed_run_id_parses_with_its_declared_version`,
  `a_retry_across_the_upgrade_is_answered_from_what_the_earlier_build_kept`).
- `src/executor/sim_identity.rs`
  (`sim_a_keyed_run_id_declares_version_eight_for_every_tenant`).
