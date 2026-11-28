---
type: ADR
title: "ADR 0163: a patch keeps an undo record"
description: "apply_patch builds an undo record before its first byte; one rollback gives the folder back from it by digest and keeps what another writer changed."
resource: /docs/adr/0163-a-patch-keeps-an-undo-record.md
tags: [larry, adr, executor, session, recovery]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: the tests under Proof run on the Oracle build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#640, larry#695, larry#696, larry#624, INVARIANTS.md, src/executor/patch.rs, src/executor/patch_undo.rs]
---

# ADR 0163: a patch keeps an undo record

## Status

Accepted. It ships in two parts. Part 1 (larry#695) is the record and the one
rollback. Part 2 (larry#696) keeps the record in `executor.db`, so the next start
undoes a patch that a `kill -9` cut. This text states only what has shipped.

## Context

A failed `apply_patch` write put each written file back without a check. A file
that another writer changed after the patch wrote it was overwritten with the old
text, and that write was lost. The folders it had made were removed by path.

## Decision

Before the first byte, `executor::patch` builds one record: the folder, each
file's path, text, mode and new BLAKE3 digest, and each folder the patch will
make.

`executor::patch::undo` is the one rollback. It decides by digest:

- The file holds the old text: nothing to do.
- The file holds the patch's new text: it is held, and the old text and mode go
  back.
- Anything else: someone wrote it since. It is kept and named in
  `PartlyApplied`.

Every name is reached through held directory descriptors, so a folder swapped for
a link receives nothing. A made folder goes only when it is empty. A temporary
file is named from the record id and the write number, so the rollback can remove
the one a failed write left. Each write syncs the file and its folder.

## Rejected

A digest check inside the old per-file restore: it keeps a second rollback beside
the one the next start needs, and it still removed folders by path. Staged files
with no record: a stray file is no state. A `git` snapshot of the folder: a
session folder need not be a repository.

## Consequences

A rollback never overwrites a text it did not write. The record holds the old text
of at most 16 files of 262,144 bytes, in memory, while the patch runs. A kill
between two writes still leaves part of the patch until part 2. Off Unix a patch
is refused.

Measured on the Oracle box (load about 10), test profile, 64 samples a size,
three rounds that alternate before and after; the median of the three p50s. A
patch of 2 files: 12.1 ms before and 12.1 ms after. Of 16 files: 103.7 ms before
and 108.3 ms after. Peak RSS 8.4 and 8.3 MB for 2 files, 8.9 and 8.9 MB for 16.

## Proof

- `sim_a_file_written_since_is_kept_and_named_by_the_rollback`, 64 seeds. It
  failed before.
- `sim_a_failed_creation_leaves_no_temporary`.
- `sim_a_rollback_gives_each_file_back_its_mode`, every write.
- `sim_a_file_held_at_the_rollback_is_named_and_kept`.
- `sim_a_link_swapped_in_mid_patch_receives_nothing_from_the_rollback`.
- `sim_a_rollback_of_a_folder_that_is_gone_names_nothing`.
- `sim_a_patch_failing_at_any_write_puts_every_file_back`.
- `a_patch_prints_its_latency_and_peak_rss`.
