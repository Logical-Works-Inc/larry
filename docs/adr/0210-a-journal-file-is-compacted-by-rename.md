---
type: ADR
title: "ADR 0210: a journal file is compacted by rename"
description: Why a durable journal retires finished runs and rewrites its file, and what the rewrite does not do.
resource: /docs/adr/0210-a-journal-file-is-compacted-by-rename.md
tags: [larry, adr, runtime, journal, durable, compaction]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the long-run sim red on the source of main then green; the runtime unit and lifetime tests and clippy on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#792, larry#489, larry#786, logicalworks-crates#1180]
---

# 0210: a journal file is compacted by rename

Status: accepted, 2026-11-29 (larry#792, part 3 of larry#489).

## Context

Only a memory journal let finished runs go. A journal file kept every run, so a durable runtime ran
at most `run_capacity` runs in its whole life, and at its byte quota took no new work. The journal
also did not know its store's ceilings (64 MiB, 100,000 records): a sync past one latched it.

## Decision

- A durable journal retires finished runs on the same rules as a memory journal.
- It then writes `<file>.next`: the retained answers, then every open entry at its own sequence. The
  new file has its own tag chain under the same key.
- It syncs `<file>.next`, renames it over the file and syncs the directory. A kill leaves one whole
  file. The next open removes a leftover `.next` after it takes the lock.
- An open refuses `Locked` when the file was replaced between its first look and its lock.
  It never waits for a lock on a file that was replaced (ADR 0023, amendment).
- A refused rewrite latches the journal as a refused sync does. The old file keeps every run.
- The journal counts its file's records and bytes. It refuses typed before a ceiling of the store,
  warns at four fifths of one and refuses new work there (ADR 0202).
- A rewrite writes every 4 MiB, so its buffers do not grow with the file.

## Consequences

- MEASURED on the SSD Nodes build box, test profile, load 8 to 12: 102,400 runs of 16 tenants, 64 to
  a tick with one effect in each tick, on one journal file: largest file 19,575,150 bytes, 3,200
  entries held, resident set 11,396 KiB at a tenth and 40,060 KiB at the end, 97 s.
- MEASURED in an earlier run with an effect for every one of 100,000 runs, before the 4 MiB writes:
  largest file 30,782,115 bytes, 7,392 entries held.
- The answers kept for retired runs still grow with every run, in memory and in the file. A file
  reaches four fifths of its store's ceiling and refuses new work typed at about 180,000 effect runs
  (ESTIMATE from the second figure). larry#786 owns that bound.
- A rewrite costs the whole of what it keeps, once for each retirement.
- A binary older than this one cannot decode a rewritten file and refuses it.
- The new chain starts at position zero. A whole file swapped for an older one is not detected, as
  before (ADR 0193).
- Where the platform gives no file identity, a second opener that races a rewrite is not detected.
- Reverse when logicalworks-crates#1180 lets the store drop a superseded generation, and its
  continuation costs less than this rewrite on the same runs.

## Rejected

- `RecordJournal::continue_with`: it keeps every superseded file, so disk and the open walk grow with
  the whole history (logicalworks-crates#1180).
- Truncate the file in place: a kill part way leaves neither history.
- A second file for the answers: two files cannot change in one step.

## Falsifiers

- `tests/sim_runtime_lifetime/file.rs`
  (`sim_a_durable_runtime_outlives_its_run_table_and_its_quota`,
  `sim_a_crash_during_the_rewrite_leaves_one_authoritative_journal`,
  `sim_a_refused_rewrite_latches_the_journal_and_loses_nothing`,
  `sim_a_hundred_thousand_runs_on_one_journal_file_stay_flat`).
- `journal::durable::rewrite::tests`.
