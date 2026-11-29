---
type: ADR
title: "ADR 0202: new work stops at a journal reserve"
description: Why the journal has a byte quota and why new work is refused before either ceiling is reached.
resource: /docs/adr/0202-new-work-stops-at-a-journal-reserve.md
tags: [larry, adr, runtime, journal, capacity, backpressure]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: a new sim red on the branch without the reserve then green; six quota sims and clippy on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#764, larry#489, E35]
---

# 0202: new work stops at a journal reserve

Status: accepted, 2026-11-29 (larry#764, part 2 of larry#489).

## Context

The journal counted entries, not bytes. Finished runs left only when the run table was full. A first
fix gave the journal a byte quota that refused the append past it. Admissions could then fill the
journal to the last byte. The tick had no room to record one acceptance, so no run ever finished.

## Decision

- `RuntimeSettings.journal_bytes` bounds the decoded bytes of the retained entries: 128 MiB unless
  set, at most 1 GiB. An append past it and a restore of a larger history are refused typed.
- A memory journal retires finished runs past four fifths of either ceiling, where Cell 05 warns.
- A new `Submit`, `Steer` or `Ask` past that line retires finished runs first and is then refused.
  It looks again only after a new fact, so a caller that retries costs no walk of the history.
- A run starts only below nine tenths of either ceiling. Until then it waits with its later
  commands. The tick reports the refusal and goes on.
- A `Cancel` and an `Answer` may use the reserve: each one ends work.
- A journal that is already full still ends the tick with the refusal (larry#219).

## Consequences

- Admitted work finishes while a tenth of each ceiling holds the facts still owed by started runs.
  A smaller journal than that can still fill.
- MEASURED on the Oracle build box, test profile: 100,000 runs of 4 tenants under a 65,536 byte
  quota end with no refusal and at most 154 journal entries.
- MEASURED in the same run: resident set 8,980 KiB at 10,000 runs and 38,788 KiB at 100,000. The
  quota does not cover what is kept for a retired run (ADR 0195).
- A journal file keeps its history, so at its quota it takes no new work until the host sets a larger
  quota and restores. Checkpoint and compaction of the file are not built.
- Reverse if a host needs the last fifth for new work: measure the facts owed by started runs and set
  the reserve from that number.

## Rejected

- Refuse only at the ceiling: admitted commands fill the journal and every later tick fails.
- Let the facts of admitted work pass the quota: the byte bound then bounds nothing.
- Reserve a count of bytes for each admitted command: the facts of a run depend on its attempts and
  its owner, which admission does not know.

## Falsifiers

- `crates/larry-runtime/tests/sim_runtime_lifetime/quota.rs`
  (`sim_a_journal_filled_by_admissions_still_finishes_every_admitted_command`,
  `sim_new_work_is_admitted_exactly_up_to_the_reserve_line`,
  `sim_a_journal_file_at_its_byte_quota_refuses_and_holds_its_size`,
  `sim_a_compaction_interrupted_half_way_restores_every_sealed_answer`).
