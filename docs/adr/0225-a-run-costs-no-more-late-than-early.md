---
type: ADR
title: "ADR 0225: a run costs no more late in a long runtime than early"
description: How the runtime sims hold a retirement to the work of what is open, and why no retire method was added.
resource: /docs/adr/0225-a-run-costs-no-more-late-than-early.md
tags: [larry, adr, runtime, retirement, projection, sim]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the counted sim red on the source of main before larry#786 and green after it, on the Oracle box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#800, larry#786, larry#415]
---

# 0225: a run costs no more late in a long runtime than early

Status: accepted, 2026-11-29 (larry#800).

## Context

Every retirement rebuilt the projection and copied the answers of every run ever retired, so a long
runtime was quadratic. ADR 0220 moved those answers to rows, which removed the copy. Nothing held
it removed.

## Decision

- The 100,000-run byte-quota sim counts the work of each retirement and asserts no time. It runs
  for two seeds, each with its own quota and its own test, so the two run side by side.
- A test-only `ProjectionBackend` wraps the fold on the real retirement path. It counts the facts
  folded, the run views kept and the run views let go.
- In each of ten blocks of 10,000 runs, for each seed: a retirement folds and keeps at most one,
  lets go at most 64 runs, and its counts equal the first block's.
- At the end of each block the view answers exactly the runs it tracks, of every run so far.
- The block times are printed as information.
- A second sim compares the view after each run with a fresh fold of the same journal, 8 seeds.
- The projection keeps `rebuild` as its one way to follow a retirement: it folds what is still open.

## Consequences

- MEASURED on the Oracle box, 2 seeds of 100,000 runs: after ADR 0220 a retirement folds 0 facts
  and keeps 0 views in each block. Before it, the view answered 10,000 runs at run 10,000 while it
  tracked 4, and the sim failed there.
- The counts do not depend on the host or its load.
- The rows a retirement writes are not counted: the runtime has no counter for them. One row set
  follows each run let go.
- A restore still folds the whole open history.
- Reverse when a retirement gets slower with history and these counts stay flat; then count the rows.

## Rejected

- A bound on elapsed time, first a fixed time and then late blocks at twice early ones: it measures
  the host, and a host that doubles its load fails an unchanged tree.
- `ProjectionBackend::retire` that removes only the leaving runs: after ADR 0220 the view holds no
  retired answer, so it would be a second way to build the same view.
- A row counter in the runtime: a public probe with no product caller.

## Falsifiers

- `crates/larry-runtime/tests/sim_runtime_lifetime/quota.rs`
  (`sim_a_hundred_thousand_runs_under_the_byte_quota_stay_flat`,
  `sim_a_wider_byte_quota_keeps_a_retirement_flat_too`,
  `sim_the_view_after_retirements_answers_as_a_fresh_fold_does`).
