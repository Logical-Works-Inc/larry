---
type: ADR
title: A receipt seed is derived under the host key and never stored
description: The state directory holds a salt, a public key and a tag for each receipt key, so reading it signs nothing.
resource: /docs/adr/0198-a-receipt-seed-is-derived-and-never-stored.md
tags: [larry, adr, receipt, keys, security]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: seeded sims and larry exec journeys on the build boxes, 2026-11-29}
status: stable
stale_after: 2026-12-27
sources: [src/executor/ledger_receipts.rs, src/executor/journal_key.rs, src/executor/keys.rs, src/executor/prepared.rs]
---

# ADR 0198: a receipt seed is derived and never stored

## Status

Accepted, 2026-11-29 (larry#501).

## Context

`executor.db` held each tenant's ed25519 seed in clear (`receipt_keys`, and the older
`receipt_key`). Whoever could read the state directory could sign a receipt as that tenant
(CWE-312, CWE-522). Per-tenant keys, a key id on each receipt and `larry key rotate` already
existed (larry#211).

## Decision

- A seed is never stored. It is the host key's keyed BLAKE3 over a domain, the tenant, the key id
  and a random 32-byte salt. The host key is the file of ADR 0193, outside the state directory.
- A row of `receipt_signers` holds the salt, the public key and a keyed tag over the tenant, the id,
  the public key and the salt. A row this host key did not write, or one changed or moved, is
  refused as `ExecError::ForeignReceiptKey`.
- A store from before this change moves once, in one immediate transaction: each clear seed becomes
  a row with no salt, which verifies and never signs, and the tenant gets the next id. The file is
  then rewritten and its write-ahead log emptied. A mark written in that transaction makes the next
  call finish a rewrite that did not complete.
- Triggers refuse a new row in either old table, so an older build fails closed on a moved store.
- `larry key` and `larry verify` make no host key, except while clear seeds remain to be moved.
- A keyed retry checks its record under the key id the record names. Before, it used the active key,
  so a rotation stranded each recorded answer.

## Rejected

- Seeds wrapped with an AEAD from `lgwks_deps` `sealed-aead`: it adds cipher crates to the build and
  keeps ciphertext in the state directory. A seed that was in clear must be retired in each case.
- The OS keystore: no estate crate owns it, and a headless host has none.
- `lgwks_bot::sealed`: its key mint and envelope are private to that crate.
- Carrying an old seed forward as the active key: it may already have been read.

## Consequences

- A lost host key makes every old row unverifiable. `larry key rotate` starts a new id; it reads no
  earlier row.
- A state directory copied to another host needs the key file that wrote it.
- A command that runs on the host (`LARRY_EXEC_OPEN`, or a model command in a container) can read
  the key file. Confined commands, the default, cannot (ADR 0182).
- A receipt forged from a copy of a seed taken before the move still verifies under its retired id.
- Old seeds in backups, snapshots or freed disk blocks are out of reach.
- A reader that holds back the checkpoint keeps the mark until a later call.

## Reverse when

The estate gets a key service that signs without releasing a seed (a secure-authority capability or
an OS keystore owner): keep the key ids, and let that service hold the seeds.

## Proof

`sim_a_reader_of_the_state_directory_finds_no_receipt_seed`,
`sim_a_state_directory_copied_to_another_host_is_refused_typed` and
`sim_a_keyed_retry_after_a_rotation_answers_from_its_record` in `tests/receipt_seed_journey.rs`;
the move, its crash points, changed and moved rows, the closed old tables and the history bound in
`src/executor/sim_receipt_seed.rs`.
