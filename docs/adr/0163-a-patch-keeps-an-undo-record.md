---
type: ADR
title: "ADR 0163: a patch keeps an undo record"
description: "A multi-file apply_patch is all or nothing across a kill -9: the ledger keeps what each file held, and the next start gives it back."
resource: /docs/adr/0163-a-patch-keeps-an-undo-record.md
tags: [larry, adr, executor, session, recovery]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: the tests under Proof run on the Oracle build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#640, larry#624, INVARIANTS.md, src/executor/patch.rs, src/executor/patch_undo.rs, src/executor/ledger_patches.rs]
---

# ADR 0163: a patch keeps an undo record

## Status

Accepted. It closes the gap ADR 0136 recorded for the patch.

## Context

`apply_patch` replaced each file whole, but a `kill -9` between two files left
half a patch: a tree no reply ever described. A session that runs on the host
(`larry eval`, and `larry acp` in a proven container, ADR 0159) patches the folder
itself.

## Decision

Before the first byte, `executor.db` keeps one record in one transaction: the
folder, each file's path, text, mode and new BLAKE3 digest, and each folder the
patch will make (migration 13). After the last write the record is deleted.

`executor::patch_undo` is the one rollback. A failed write calls it at once. Every
run's start calls it for each record whose run holds no lock, newest record
first, because a later patch may be written over an earlier one. It decides by
digest:

- The file holds the old text: nothing to do.
- The file holds the patch's new text: the old text and mode go back.
- Anything else: someone wrote it since. It is kept and named on stderr.

A temporary file is named from the record id and the write number, so a start can
remove the one a kill left. Each write syncs the file and its folder. A folder
swapped for a link receives nothing. A failure that can pass (a held file, a
failing device or mode) keeps the record for the next start. Two starts at once
undo a record once, under the store's write lock.

## Rejected

A redo record that finishes the patch at the next start: it writes files for a run
that is gone, and its staged files sit in the person's folder until then. Staged
files with no record: a stray file is no state. A `git` snapshot of the folder: a
session folder need not be a repository.

## Consequences

The record holds file text in `executor.db`, at most 16 files of 262,144 bytes,
and only while a patch runs or until a start undoes it. A patch the person saw as
approved is undone, not finished, after a kill; the model reads the files again.
The undo happens at the next start, not at the kill. Off Unix a patch is refused.

Measured on the Oracle box, test profile, 64 samples a size, back to back. A patch
of 2 files: p50 11.9 ms before and 23.1 ms after, p99 28.0 and 35.3 ms. Of 16 files:
p50 94.3 and 112.2 ms, p99 169.4 and 150.2 ms. Peak RSS 8.0 and 10.1 MB, then 8.5
and 10.6 MB; the after run also holds the ledger open.

## Proof

- `sim_a_patch_stopped_after_any_write_recovers_to_one_side`, every write.
- `sim_a_kill_inside_a_write_leaves_no_temporary`, 64 seeds.
- `sim_two_cut_patches_of_one_file_are_undone_newest_first`, 32 seeds.
- `sim_a_file_changed_after_the_kill_is_kept_and_named`.
- `sim_a_link_swapped_in_after_the_kill_receives_nothing`.
- `sim_a_live_run_keeps_its_patch`, `sim_starts_at_once_undo_a_cut_patch_once`.
- `sim_a_held_file_keeps_the_record_for_the_next_start`.
- `sim_a_ledger_that_refuses_leaves_the_tree_as_it_was`.
- `sim_a_patch_failing_after_its_last_write_is_given_back`.
- `a_binary_killed_mid_patch_is_undone_by_the_next_start`, the shipped `larry eval`
  session on the host, killed, then `larry exec` on the same state.
