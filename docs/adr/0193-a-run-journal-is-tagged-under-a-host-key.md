---
type: ADR
title: A run journal is tagged under a key the state directory does not hold
description: Every journal record carries a keyed BLAKE3 tag, so a writer of the state directory cannot rewrite approvals, receipts or budgets.
resource: /docs/adr/0193-a-run-journal-is-tagged-under-a-host-key.md
tags: [larry, adr, journal, integrity, security]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: seeded sims and larry exec journeys on the Oracle box, 2026-11-28}
status: stable
stale_after: 2026-12-26
sources: [crates/larry-runtime/src/journal/key.rs, crates/larry-runtime/src/journal/durable.rs, src/executor/journal_key.rs, src/executor/prepared.rs]
---

# ADR 0193: a run journal is tagged under a host key

## Status

Accepted, 2026-11-28 (larry#487). It gives way when logicalworks-crates#1178 lands.

## Context

The journal file is the estate store `lgwks_bot::kernel::journal::RecordJournal`. Its chain has no
key. A process that can write the state directory can edit, drop or reorder records, append them
again through the same public store and get a chain that verifies (larry#487, CWE-354, CWE-345).
The store takes no key: gap logicalworks-crates#1178.

## Decision

- Each record is one version byte, the entry, and a keyed BLAKE3 tag over its position, the tag
  before it and the entry (RFC 2104). A record that does not verify is refused before it is decoded,
  as `RuntimeError::JournalUnauthenticated`. `Journal::open` takes the `JournalKey`.
- The executor keeps one host key outside the state directory: `LARRY_JOURNAL_KEY_FILE`, else
  `.config/larry/journal.key` under the home directory. It is made once from 32 random bytes,
  mode 0600. A path inside the state directory, a link, a file others read or a malformed file
  refuses the run before any journal is touched.
- A task's journal is tagged under a key derived from the host key and the task id. A run id binds
  its tenant, so two tenants never share a journal key, and a journal copied under another task's
  name does not open.
- A journal written before this change has no version byte. `Journal::adopt` reads it. The executor
  adopts a state directory only until the first start whose recovery keeps no journal, then writes
  a mark beside the key file, outside the state directory. From then on an unkeyed record is
  refused. Nothing is rewritten, and the first keyed record binds the unkeyed records ahead of it.
- Recovery sets an unauthenticated journal aside as `<task>.refused`.

## Rejected

- An ed25519 seal per checkpoint under the tenant's receipt key: that key is a row of
  `executor.db`, inside the directory the attacker writes.
- A second chained store beside `RecordJournal`: a copy of the owner. The tag is a field of the
  record, and goes when the store takes a key.
- A key per tenant: a journal's name carries no tenant, and recovery reads every journal.
- Accepting unkeyed records for ever: a writer strips the tags and every record is "old".

## Consequences

Each record grows by 33 bytes, and the executor makes one key file on its first run. These limits
remain.

- Cutting whole records off the tail, or deleting the file, is not seen: the tail is anchored
  nowhere outside the file (asked for in logicalworks-crates#1178).
- A command that runs on the host (`LARRY_EXEC_OPEN`, or a model command in a container) can read
  the key file. Confined commands, the default, cannot (ADR 0182).
- Journals found before a state directory is marked are taken on trust.
- A journal an old build still holds open while the mark is written is refused if it dies later.
  Its bytes are kept.
- The mark needs a writable directory beside the key file. Without one, each run is refused and
  names the mark.

## Reverse when

logicalworks-crates#1178 gives `RecordJournal` a chain key: delete `journal::key`, pass the derived
key to the store and keep the version byte to read what was written meanwhile.

## Proof

`a_rewritten_journal_with_a_recomputed_chain_is_refused` (edit, drop, swap, repeat, strip, foreign
key), `a_journal_written_before_the_key_restores_only_while_it_is_adopted`,
`sim_two_tenants_keep_separate_journal_keys`,
`sim_a_journal_from_before_the_key_is_adopted_until_one_start_settles_the_state`,
`sim_a_leftover_journal_this_host_did_not_tag_is_set_aside_refused`, and the `larry exec` journeys
in `tests/executor_journey/keyed.rs`.
