---
type: ADR
title: "ADR 0163: a patch keeps an undo record"
description: "A multi-file apply_patch is all or nothing across a kill -9: the ledger keeps what each file held, one rollback gives it back by digest, and the next start runs it."
resource: /docs/adr/0163-a-patch-keeps-an-undo-record.md
tags: [larry, adr, executor, session, recovery]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: the tests under Proof run on the Oracle build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#640, larry#695, larry#696, larry#624, INVARIANTS.md, src/executor/patch.rs, src/executor/patch_undo.rs, src/executor/ledger_patches.rs]
---

# ADR 0163: a patch keeps an undo record

## Status

Accepted. It shipped in two parts: the record and the one rollback (larry#695),
then the record kept in `executor.db` and undone by the next start (larry#696).
It closes the kill gap ADR 0136 recorded for the patch.

## Context

A failed `apply_patch` write put each written file back without a check, so a file
another writer had changed since was overwritten with the old text. A `kill -9`
between two files left half a patch: a tree no reply ever described. A session
that runs on the host (`larry eval`, and `larry acp` in a proven container, ADR
0159) patches the folder itself.

## Decision

Before the first byte, `executor.db` keeps one record in one transaction: the
folder, each file's path, text, mode and new BLAKE3 digest, and each folder the
patch will make (migration 14). After the last write the record is deleted.

`executor::patch::undo` is the one rollback. A failed write calls it at once.
Every run's start calls it for each record whose run holds no lock, newest record
first, because a later patch may be written over an earlier one. It decides by
digest:

- The file holds the old text: nothing to do.
- The file holds the patch's new text: it is held, and the old text and mode go
  back.
- Anything else: someone wrote it since. It is kept and named, in
  `PartlyApplied` or on standard error.

Every name is reached through held directory descriptors, so a folder swapped for
a link receives nothing. A made folder goes only when it is empty. A temporary
file is named from the record id and the write number, so a start can remove the
one a kill left. Each write syncs the file and its folder. A failure that can pass
(a held file, a failing device or mode) keeps the record for the next start. Two
starts at once undo a record once, under the store's write lock.

## Rejected

A redo record that finishes the patch at the next start: it writes files for a run
that is gone. A digest check inside the old per-file restore: it keeps a second
rollback and still removes folders by path. Staged files with no record: a stray
file is no state. A `git` snapshot of the folder: a session folder need not be a
repository.

## Consequences

A rollback never overwrites a text it did not write. The record holds the old text
of at most 16 files of 262,144 bytes, only while a patch runs or until a start
undoes it. A patch the person approved is undone, not finished, after a kill; the
model reads the files again. The undo happens at the next start, not at the kill.
Off Unix a patch is refused.

Measured on the Oracle box, test profile, 64 samples a size, three rounds that
alternate before and after, at load 15 to 20; the median of the three rounds. The
record costs two durable commits. A patch of 2 files: p50 13.4 ms before and
22.8 ms after, p95 18.7 and 26.8 ms, p99 21.9 and 36.4 ms, peak RSS 9.0 and
10.4 MB. Of 16 files: p50 103.5 and 108.2 ms, p95 136.5 and 137.1 ms, p99 143.6
and 163.3 ms, peak RSS 9.6 and 11.1 MB. The after run also holds the ledger open.

## Proof

- Rollback: `sim_a_file_written_since_is_kept_and_named_by_the_rollback` (64
  seeds), `sim_a_failed_creation_leaves_no_temporary`,
  `sim_a_rollback_gives_each_file_back_its_mode`,
  `sim_a_file_held_at_the_rollback_is_named_and_kept`,
  `sim_a_link_swapped_in_mid_patch_receives_nothing_from_the_rollback`,
  `sim_a_rollback_of_a_folder_that_is_gone_names_nothing`,
  `sim_a_patch_failing_at_any_write_puts_every_file_back`.
- After a kill: `sim_a_patch_stopped_after_any_write_recovers_to_one_side`,
  `sim_a_kill_inside_a_write_leaves_no_temporary` (64 seeds),
  `sim_two_cut_patches_of_one_file_are_undone_newest_first` (32 seeds),
  `sim_a_file_changed_after_the_kill_is_kept_and_named`,
  `sim_a_link_swapped_in_after_the_kill_receives_nothing`,
  `sim_a_live_run_keeps_its_patch`, `sim_starts_at_once_undo_a_cut_patch_once`,
  `sim_a_held_file_keeps_the_record_for_the_next_start`,
  `sim_a_patch_of_a_folder_that_is_gone_drops_its_record`.
- The ledger: `sim_a_ledger_that_refuses_leaves_the_tree_as_it_was`,
  `sim_a_patch_failing_after_its_last_write_is_given_back`.
- The shipped binary: `a_binary_killed_mid_patch_is_undone_by_the_next_start`, a
  `larry eval` session on the host, killed, then `larry exec` on the same state.
- Cost: `a_patch_prints_its_latency_and_peak_rss`.
