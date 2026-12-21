---
type: ADR
title: "ADR 0066: the mutants lane detects renames and judges a bounded sample"
description: Why the lane diffs with -M, and why one machine an architecture judges at most 6 mutants spread over the changed lines.
resource: /docs/adr/0066-mutants-lane-renames-and-capacity.md
tags: [larry, adr, ci, mutants]
generated: {by: claude-code, at: 2026-11-19}
verified: none
reviewed: {by: claude-code, method: cargo mutants 27.1.0 --list on the PR #342 diff with and without -M, and the shard outcomes of run 44578190558, 2026-11-19}
status: accepted
stale_after: 2027-02-19
sources: [larry#341, larry#310, /docs/adr/0064-ci-mutants-lane.md, https://git-scm.com/docs/gitdiffcore, https://mutants.rs/in-diff.html]
---

# 0066: the mutants lane detects renames and judges a bounded sample

Status: accepted, 2026-11-19 (larry#341). Amends ADR 0064's diff and shard cap.
Its 96 shards of 3 are reversed, 2026-12-21 (larry#944). Director: "10-20x reduction in compute usage. NOW."

## Reversal: one machine an architecture

Measured on run 50734540784 (PR #1042, 89 mutants): 90 machines and 656 job minutes, about 200 s of
build and 6 s of tests for each mutant, 0 missed and none judged apart.

- Each architecture runs one shard of at most 6 mutants, with incremental compilation on. It pays
  the package's build once, then 26 to 172 s a mutant. Measured on the same pull request: 26.5 job
  minutes on 10 mutants (run 50867255685), 28.6 on 7 on slower machines (run 50870529070).
- A plan with more is judged on every n-th mutant, `n = ceil(count / 6)`, so each changed file is
  sampled in proportion. No pull request is refused for its size.
- The sample starts at the first mutant, so the code alone picks it for a given base branch. A pull
  request into another base has another diff, so another sample. A start picked by the head
  commit, the run or the pull request number was tried and refused in review: each can be made
  again with no code change until an easier sample passes.
- The cost: a gap in the tests on lines outside the sample can pass this lane, an author can work
  out which lines those are, and an edit that adds or drops a mutant moves the sample. A sample
  with no viable mutant fails, though viable ones may lie outside it.
- Reverse this if a defect reaches main on changed lines the sample left out, if samples with no
  viable mutant hold up more than 1 pull request in 50, or if a machine is cut
  at its 55-minute limit, which outlasts six mutants that all hang.

The `-M` diff below stands. The rest records the sizing this replaced.

## Context

PR #342 moved eight `X/mod.rs` files to `X.rs` (the `mod_module_files` floor lint). The lane
diffed with `--no-renames`, so each moved file showed as all new lines. The plan listed 572
mutants. 358 of them sat on lines nobody changed: `mascot.rs` moved unchanged and planned 64.

ADR 0064 capped the matrix at 16 shards and made the shard timeout the overflow answer. At 36
mutants a shard, 15 of 16 shards hit the 15-minute timeout. The verdict then failed closed with
311 mutants unjudged. Measured in that run: a viable mutant took 60 to 220 s, an unviable one
about 10 s, and every shard that held 4 or more mutants was cut at the timeout.

## Decision

- The plan diffs with `git diff -M`. A move is a rename, so only its changed hunks plan
  mutants. cargo-mutants reads rename diffs, including moves with no hunk
  (`parse_diff_with_only_moves`, cargo-mutants#580). On the same PR #342 tree, `--list` gives
  266 mutants with `-M` and 572 without.
- The matrix holds at most 96 shards (`MUTANTS_MAX_SHARDS`) of at most 3 mutants each
  (`MUTANTS_SHARD_CAPACITY`). 3 times the slowest measured mutant (220 s) is 660 s, inside the
  15-minute timeout.
- A plan past 96 times 3 (288 mutants) fails in the plan job and names the count and the
  capacity. It no longer runs shards that the timeout will cut.
- cargo-mutants hands shard k the k-th run of `ceil(count / n)` mutants. So the plan sets
  `per = max(2, ceil(count / 96))` and `n = ceil(count / per)`, and no shard is empty. With
  `n = 96`, PR #342's 266 mutants filled shards 0 to 88 only, and 89 to 95 wrote no outcomes
  file (run 44638202506). That run judged all 266: 102 caught of 139 viable, 73.4%.

## Consequences

- A PR past 288 mutants on its changed lines is red within minutes, and says to split.
- A PR near the cap queues up to 96 hosted shards. The wall time grows with the org's job
  concurrency. ESTIMATE, not measured: about 25 minutes at 20 concurrent jobs.
- `tests/ci_fallback_job.rs` holds the `-M` diff and the bounds; `tests/mutants_plan_adversary_journey.rs`
  (`sim_the_code_alone_picks_the_sample`) runs the plan step.

## Rejected

- Exclude moved files from the lane. That also drops the lines a move did change, so the
  gate would judge less code than changed.
- Raise the shard timeout. A longer shard still fails at some size, and it fails later.

Reversal: if a shard of 3 is cut at its timeout, or the queue for 96 shards pushes the lane
past 30 minutes on a PR, this ADR reopens with that run's numbers.
