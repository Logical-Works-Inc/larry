---
type: ADR
title: "ADR 0225: a run costs no more late in a long runtime than early"
description: How the runtime sims hold a retirement to the cost of what leaves, and why no retire method was added.
resource: /docs/adr/0225-a-run-costs-no-more-late-than-early.md
tags: [larry, adr, runtime, retirement, projection, sim]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the timed sim red on the source of main before larry#786 and green after it, on the Oracle box, 2026-11-29}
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

- The 100,000-run byte-quota sim times each 1,000 runs and prints each block of 10,000.
- The fastest 1,000 runs of the last 30,000 take at most twice the fastest of the first 30,000. The
  minimum is what a loaded host moves least. No fixed time is asserted.
- A second sim compares the view after each run with a fresh fold of the same journal, 8 seeds.
- The projection keeps `rebuild` as its one way to follow a retirement: it folds what is still open.

## Consequences

- MEASURED on the Oracle box, the sim alone: the ten blocks took 1,063 to 6,744 ms and the fastest
  1,000 runs 75.7 ms early and 396.0 ms late before ADR 0220; 1,668 to 2,243 ms, 169.6 ms and
  135.8 ms after it.
- MEASURED with 34 other sims on the same cores: 186.3 ms early and 142.8 ms late.
- A host that doubles its load for the last 30,000 runs and holds it there would turn the sim red.
- A restore still folds the whole open history.
- Reverse when the sim is red on an unchanged tree; then count the rows a retirement reads instead.

## Rejected

- `ProjectionBackend::retire` that removes only the leaving runs: after ADR 0220 the view holds no
  retired answer, so it would be a second way to build the same view.
- A fixed time per block: it measures the host, not the runtime.

## Falsifiers

- `crates/larry-runtime/tests/sim_runtime_lifetime/quota.rs`
  (`sim_a_hundred_thousand_runs_under_the_byte_quota_stay_flat`,
  `sim_the_view_after_retirements_answers_as_a_fresh_fold_does`).
