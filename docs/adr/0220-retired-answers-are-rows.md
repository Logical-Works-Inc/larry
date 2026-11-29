---
type: ADR
title: "ADR 0220: the answers of retired runs are rows beside the journal"
description: Why what a retired run answers moved from memory to SQLite, and how a crash and an altered database are handled.
resource: /docs/adr/0220-retired-answers-are-rows.md
tags: [larry, adr, runtime, journal, sqlite, retirement]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the lifetime sims red on the source of main then green; every larry-runtime test and workspace clippy on the Oracle box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#786, larry#489, larry#792, logicalworks-crates#1180]
---

# 0220: the answers of retired runs are rows beside the journal

Status: accepted, 2026-11-29 (larry#786, part 3 of larry#489).

## Context

A retired run left its tenant, last state, command ids and operations in memory, and in a rewritten
journal file (ADR 0210). Both grew with every run: about 340 bytes of resident set for each run, and
a file that reached its store's ceiling. The byte quota did not count them.

## Decision

- Those answers are rows of a SQLite database, opened through `lgwks_deps::sqlite` (the estate owner;
  `larry-runtime` declares no driver). One row for each run, command id and operation, each naming its
  tenant. The key is the identity: another tenant that names it is refused by name.
- A journal file's database is `<file>.retired`, readable by its owner alone. A memory journal uses a
  private temporary database with a 2 MiB page cache and its rollback journal in memory: it dies with
  the process, so a journal file for it would be made and removed at every retirement for nothing.
- A retirement is one batch in one transaction, committed before the journal file is rewritten.
- The rewritten file holds a keyed seal: the last batch and a digest chain over every batch to it.
- An open derives the chain again. Rows that are missing or changed are `RetiredUnproven`. Only after
  the chain holds are rows past the seal dropped: their rewrite never took its place.
- A clone reads the shared rows up to its seal. Its first retirement copies them to its own database.
- `Runtime::status(tenant, run)` answers a retired run. The projection answers tracked runs only.
- Spend and shed-fact totals stay in memory and in the file: they grow with tenants, not runs.

## Consequences

- MEASURED on the Oracle box, 4 cores, 100,000 runs of 16 tenants: resident set 11,424 to 40,016 KiB
  from run 10,000 to run 100,000 before, 10,644 to 12,048 KiB after.
- MEASURED, 102,400 runs on one journal file: largest journal file 19,575,150 bytes before, 2,401,928
  after; the database holds 18,395,136 bytes (about 180 bytes a run) and a log of 4,408,432.
- MEASURED cold build of `larry-runtime`, median of three, load 9 to 14: 289.8 s before, 303.7 s
  after. Normal dependencies 41 before, 47 after. Peak build memory 611 MB before, 615 MB after.
- Disk still grows with history, as it must: a retired run's replay is refused for as long as the
  journal lives. No row is ever removed from a sealed batch.
- The journal is two files. A copy of the journal file without its database does not open.
- Each admission reads up to three rows. An open reads every row once to derive the chain.
- A file rewritten by the build of ADR 0210 holds its answers as records this build does not decode,
  and is refused typed. No shipped command wrote one: the executor uses a journal for each task.
- Reverse when Logical-DB ships a store larry can take, and its admission and restore times on these
  sims are no worse; then the rows move there.

## Rejected

- Keep the answers in memory: 38,788 KiB at 100,000 runs, growing for as long as the process lives.
- A hand-written indexed file: state that outlives a run lives in a database, and this would be a
  second one.
- `RecordJournal::continue_with` as the checkpoint: it keeps every superseded file
  (logicalworks-crates#1180). The rename of ADR 0210 already drops the history.
- Drop old answers by age or count: a replay of a dropped run would be admitted and run again.

## Falsifiers

- `crates/larry-runtime/tests/sim_runtime_lifetime.rs`
  (`sim_a_hundred_thousand_sequential_runs_on_one_runtime`).
- `crates/larry-runtime/tests/sim_runtime_lifetime/answers.rs`
  (`sim_a_retired_status_answers_its_owner_only`,
  `sim_a_crash_between_the_rows_and_the_rename_restores`,
  `sim_missing_or_altered_retired_rows_are_refused`,
  `sim_a_cloned_journal_retires_into_rows_of_its_own`).
- `crates/larry-runtime/tests/sim_runtime_lifetime/file.rs`
  (`sim_a_hundred_thousand_runs_on_one_journal_file_stay_flat`).
