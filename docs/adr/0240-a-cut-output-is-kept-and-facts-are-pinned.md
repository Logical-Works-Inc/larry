---
type: ADR
title: "ADR 0240: a cut output is kept and facts are pinned"
description: Why a session keeps each cut command output under a ref the model can read by range, and why compaction carries a pinned block.
resource: /docs/adr/0240-a-cut-output-is-kept-and-facts-are-pinned.md
tags: [larry, adr, session, compaction]
generated: {by: claude-code, at: 2026-12-01}
verified: {by: claude-code, method: the output store, session and compaction sims red then green, 2026-12-01}
status: accepted
stale_after: 2027-06-01
sources: [larry#272, larry#255, larry#235, ADR 0044, ADR 0151, "https://github.com/openai/codex", "https://cwe.mitre.org/data/definitions/770.html"]
---

# 0240: a cut output is kept and facts are pinned

Status: accepted, 2026-12-01 (larry#272).

## Context

A command's output is shown cut: its first 2 KiB and last 6 KiB per stream. To see the
middle of a long log the model ran the command again, which costs time, can differ and can
repeat a side effect. Compaction folds old steps into a record of at most 64 lines, so a file
changed or a check failed early in a long session left the request by turn 200.

## Decision

- `executor::outputs::Outputs` keeps each cut output whole, redacted before it is kept, under
  the first 16 hex of its BLAKE3. The store holds at most 64 MiB a session and lets the oldest
  go first. It reads no clock and no random source.
- The cut output's status line names the ref and the whole length.
- `read_output {ref, offset, length}` is a JSON reply and a tool. It shows at most 8,192 bytes,
  both ends on character boundaries, under a line naming the range. It makes no new effect, so
  it asks the person nothing and counts as a read. A ref the store does not hold, and an offset
  past the end, are typed refusals the model reads.
- `compact::Pins` is noted on every pushed answer: files changed (edits and patches, at most
  32, older ones counted), the last check that passed, and the checks still failing (at most 8;
  a later pass of the same command closes one). Each line is at most 160 bytes.
- The record turn carries the pinned block after its lines. No fold and no record bound drops
  it. A window too small for the head and the block is `Overflow::Irreducible`, never a silent cut.
- The goal is the task turn, which never changes, so it is already pinned.

## Consequences

- A session reads any part of a 1 MiB log for at most 8 KiB a step, with no command rerun.
- Over 200 turns of cut outputs every request stays in its window, and the facts of turn 3
  are in the request at turn 200.

## Rejected

- Running the command again to see the middle: slower, it can differ, and it repeats effects.
- A model-written summary at compaction: a paid call per compaction, not deterministic, and a
  failed summary cuts facts with no error (the weak spot larry#272 names in other harnesses).

## Falsifiers

- `executor::outputs::sim` (`sim_every_range_of_a_kept_output_reads_back_whole`,
  `sim_the_store_holds_its_bound_and_lets_the_oldest_go`, `an_unknown_ref_is_refused_by_name`,
  `a_range_narrower_than_its_character_still_shows_it`).
- `executor::session::sim_run::tools::outputs`
  (`sim_outputs_a_cut_log_reads_back_by_its_ref_in_a_session`).
- `executor::compact::sim::pins` (`sim_compaction_pins_turn_three_facts_to_turn_two_hundred`,
  `sim_compaction_pins_keep_their_bounds_and_close_a_passed_failure`,
  `sim_compaction_a_window_below_the_pins_is_refused_by_type`).
