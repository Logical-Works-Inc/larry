---
type: ADR
title: "ADR 0273: the suite runs on Windows, but for one list"
description: Why the tests compile and run on Windows in CI, and why each suite that cannot run there yet is a row in one checked file with its reason and the stage that brings it back.
resource: /docs/adr/0273-the-suite-runs-on-windows-but-for-one-list.md
tags: [larry, adr, tests, ci, windows]
generated: {by: claude-code, at: 2026-12-24}
verified: {by: claude-code, method: "tests/windows_gates.rs on Linux; the Windows suite under Wine and once on `windows-latest`, before the gates of the journal defect below, 2026-12-24"}
status: proposed
stale_after: 2027-06-24
sources: [larry#1068, larry#1074, logicalworks-crates#1443, larry#962, larry#945, larry#1059, ADR 0270, "https://doc.rust-lang.org/reference/conditional-compilation.html", "https://doc.rust-lang.org/reference/items/modules.html"]
---

# 0273: the suite runs on Windows, but for one list

Status: proposed, 2026-12-24 (larry#1068). Amends ADR 0270, whose CI job ran no test on Windows.

## Context

ADR 0270 made Windows a target that builds and refuses. Its tests did not compile there: most
took a name from `std::os::unix`. So nothing held the Windows half of the code but reading it, and the
stages of larry#1068 would each have landed unproven. Some suites still cannot run: the store, a
command, a clone and a held directory are refused there, and a test of what they do has no subject.

## Decision

- `windows-latest` lints every target and runs `cargo nextest run --workspace` with no filter, after
  the smoke step. A test that does not run there is one a `cfg` keeps out of the build.
- `tests/windows_gates.txt` names each of those, a whole module by one row, under its reason and the
  larry#1068 stage that brings it back. `none` is for a subject only a Unix host has.
- `tests/windows_gates.rs` reads the source for Linux, macOS and Windows and fails on every platform
  when a test the others hold is not in the Windows one and has no row, or a row names no such test.
  It compares tests, not `cfg`s, so a module declared once for each system hides none.
- The reader, `tests/support/gate_reader.rs`, follows `mod`, `#[path]` and `include!`. Each binary
  that holds tests mounts it and fails unless the source reads as the exact list it prints, so a
  spelling the reader cannot follow is found in the library too, where most gated tests are.
- A gate stands on the `mod` line or on the test. A file may not switch itself off with an inner
  `#![cfg(..)]`, a predicate the reader does not know is an error, and so are an `ignore` and a
  `cfg_attr` that adds one or decides what is built.
- A test about behaviour Windows shares runs there. The shared helpers in `tests/support` and
  `executor::sim_tree` take the platform's own way to link, to name a file no text holds, to
  read a resident set and to spell a rooted path. Reading a resident set starts a PowerShell
  there, so a loop that reads a hundred reads ten, and a benchmark of 64 samples one. A file opened
  there is dear too: `sim_journal_bytes` opens each cut of a journal on Linux and macOS, and on Windows,
  once its row goes, those that halve down to each record's end.

## Consequences

- A stage of larry#1068 is done when its rows are gone, and the rows are what it must prove.
- Running it found a defect. After the rename that replaces a file, Larry flushes the directory,
  and Windows refuses that on a handle opened to read. Every journal rewrite and retirement, and the
  written tracker page, failed there after the new file was in place. `sync_directory` opens the
  directory to write on Windows, as its flush asks.
- The first run on `windows-latest` ran 1,501 tests in 93 s and 41 failed (MEASURED 2026-12-24). In 37
  a journal that holds a record could not be opened again with `lgwks_runtime` 0.1.0: it replays
  through a second handle, which its own lock shuts out on Windows, and it cuts a torn tail through
  one that may only append (logicalworks-crates#1443). The `larry` command refuses every task there, so
  only a program that embeds the runtime can meet it. Larry takes the fixed
  release, 0.3.0, in larry#1087; the rows that name it go with the state storage.
- A test that reads a journal another handle holds cannot on Windows. It reads the same history made
  again beside it, and on Linux and macOS holds the two equal.
- A row for a whole module may hold tests that need nothing of its stage; they come back with it. With
  the store, a held directory and every command made to refuse on Linux as Windows does, 196 of the
  1,161 tests gated then still passed (MEASURED 2026-12-24): tests of the suites' own helpers, of Unix
  behaviour, and some of pure functions that Linux and macOS run.
- The job takes longer, up to its bound of 45 minutes. It has no build of nextest from source for an
  install that fails: the job fails, and is run again.
- What Windows decides stays tested on Linux and macOS too, by the platform argument of ADR 0270.

## Rejected

- A nextest filter in the workflow: a test left out by name reads as green, and still has to compile.
- `#[ignore]`: AGENTS.md forbids it, and it carries no reason a test can check.
- A row for each test: over 1,100 rows, which nobody would read.
- A cross-build tested under Wine in CI: Wine makes no symbolic link and refuses an unlock Windows
  allows, so it fails tests that pass there.

## Falsifiers

- A test Linux runs, Windows does not, and the list does not name.
- A row whose suite would pass on `windows-latest` with its `cfg` removed.
