---
type: ADR
title: "ADR 0256: A test start keys its own tree, and a start prunes lost marks"
description: Every test start of the executor names its journal key file beside its own state tree, and each start prunes the adoption marks of state directories that are gone, at most 1,024 marks a settle.
resource: /docs/adr/0256-a-test-start-keys-its-own-tree-and-prunes.md
tags: [larry, adr, tests, journal-key, ephemeral]
generated: {by: claude-code, at: 2026-12-07}
verified: {by: claude-code, method: the red then green runs of executor::sim_key_marks and tests/journal_key_hygiene.rs, and the entry count under the build user's real ~/.config/larry read before and after a focused executor-test run on toronto, 2026-12-07}
status: accepted
stale_after: 2027-06-07
sources: [larry#913, larry#487, ADR 0193, larry#200]
---

# 0256: A test start keys its own tree, and a start prunes lost marks

Status: accepted by the Director, 2026-12-07 (larry#913, a leaf of the readiness sweep larry#200).
Approved-By: AskUserQuestion d47124da-eb64-4dab-8432-2ff044a424eb/toolu_01CcCQcv9v1ES9516HwrXv2q
Director answer: "Accept (Recommended)"

## Context

MEASURED 2026-12-04 (larry#913): the real `~/.config/larry` held 95,720 entries on the
Mac and 33,448 on Oracle, nearly all `journal.key.adopted.<blake3 of a state dir>` marks.
`HostKey::for_start` keeps the adoption mark beside the key file (larry#487), and a test
that names no `LARRY_JOURNAL_KEY_FILE` falls back to `$HOME/.config/larry/journal.key`,
so every test state directory left one mark in the operator's real home forever, and the
listing slowed every key read beside it.

## Decision

- Every test start of the executor names its key file inside its own guarded tree: the
  shared support derives a `.host-key` sibling beside each guarded state tree
  (`tests/support/journal_key.rs` for children, `executor::sim_tree` for in-crate sims),
  the product's first start mints the key there owner-only, both guards remove it
  when the tree drops, and a source rule (`tests/journal_key_hygiene.rs`) refuses
  a test file that starts the executor or builds a `larry` child with a state
  directory and names no journal key injection. In-crate sims keep fixed keys
  through `sim_tree::key_file` so seeded replays stay byte-identical.
- In the product, an adoption mark carries its state directory's path as content, and
  each process's first start prunes the marks whose directory no longer exists: at most
  1,024 marks read per start, in name order. A mark that names no directory (an older
  binary's, or a path that is not text) is kept, and a directory that cannot be asked
  for is kept, and a mark whose content is not the directory its own name digests is
  kept, so the prune removes only what it can prove gone. The operator clears
  the legacy empty marks.

## Consequences

- A test run of the whole suite adds nothing under the operator's home; the key tree
  lives and dies beside the test's own state tree.
- A real operator's key directory shrinks over successive starts instead of growing
  forever, at a bounded cost: 1,024 marks of one directory a start, each read bounded
  at 4,096 bytes.
- The prune is advisory: content names a directory so a prune can check it; the mark's
  name stays the adoption identity (ADR 0193), so an old binary reads a new mark and a
  new binary reads an old one unchanged.

## Rejected

- Pruning by listing age or mtime: a live state directory resting between starts reads
  stale and loses its adoption mark, which reopens its keyed journals to adoption.
- Keeping the mark inside the state directory: the state directory's writer must not
  hold the adoption proof (larry#487), so a tampered state could forge adoption.
- Per-test environment edits without shared support: sixty journey call sites and two
  dozen closures would drift, and the next test would leak again.

## Falsifiers

- `executor::journal_key::sim` (`sim_key_marks.rs`): `sim_a_first_start_leaves_no_entry_in_the_operators_home`,
  `sim_a_mark_whose_state_directory_is_gone_is_pruned_at_the_next_start`,
  `sim_the_prune_takes_at_most_its_bound_of_marks_a_start`,
  `sim_a_mark_that_names_no_state_directory_is_kept`,
  `sim_a_mark_whose_content_is_not_its_own_directory_is_kept`,
  `sim_a_dead_mark_after_a_mismatched_mark_is_still_pruned`,
  `sim_a_dead_mark_after_a_legacy_mark_is_still_pruned`,
  `sim_a_file_named_almost_like_a_mark_is_left_alone`,
  `sim_a_vanished_mark_is_skipped_not_refused`,
  `sim_an_unwritable_key_directory_fails_the_start`,
  `sim_a_scratch_removes_the_key_tree_beside_it_when_it_drops`,
  `the_prune_scans_exactly_the_bound_the_sim_pins`.
- `tests/journal_key_hygiene.rs`: `every_executor_start_in_test_code_names_its_own_key_file`,
  `every_larry_child_spawner_names_the_key_file_it_injects`,
  `a_temp_guard_removes_its_key_beside_it_when_it_drops`.
- Reverses if a start under a crowded key directory passes its latency budget anyway
  without the bound, or if a live state directory's mark is ever pruned.
