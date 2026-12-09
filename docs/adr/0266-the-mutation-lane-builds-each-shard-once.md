---
type: ADR
title: "ADR 0266: the mutation lane builds each shard once and rebuilds only what a mutant touches"
description: Why the shard step compiles incrementally and a shard holds ten mutants, so the lane stops paying a full build for every pair of mutants.
resource: /docs/adr/0266-the-mutation-lane-builds-each-shard-once.md
tags: [larry, adr, ci, mutants, incremental, speed]
generated: {by: claude-code, at: 2026-12-09}
verified: {by: claude-code, method: outcomes.json phase_results of run 48233106071 and tests/ci_fallback_job.rs, 2026-12-09}
status: proposed
stale_after: 2027-03-09
sources: [larry#944, larry#310, larry#945, docs/adr/0064-ci-mutants-lane.md, docs/adr/0066-mutants-lane-renames-and-capacity.md, docs/adr/0095-the-mutation-lane-judges-two-architectures.md, docs/adr/0098-the-mutation-verdict-runs-from-main.md]
---

# 0266: the mutation lane builds each shard once and rebuilds only what a mutant touches

Status: proposed, 2026-12-09 (larry#944). Accepted when the receipt below is filled in.
Approved-By: AskUserQuestion PENDING (the lead holds the id)
Director answer: "MUTATION TEST SHOULD NOT TAKE THIS LONG. GOOGLE DOES THEIR ENTIRES WITHIN 15 MINUTES ON A SIGNIFICANTLY LARGER REPO."

## Context

The same day: "ALL CI SHOULD BE FAST, EFFICINET AND META CHECKING WHERE POSSIBLE TO SAVE TIME" and
"BETWEEN TORONTO SSD NODES BOX, ORACLE AND GH RUNNERS UNDER 50k MINUTES A MONTH".

Measured on hosted runners: `mutants` cost 35,000 to 53,000 job minutes a month. Run 48110554624,
aarch64: 37 mutants, 7,483 s of build and 443 s of tests, 202 s of build for each mutant. Run
48233106071 (this branch, 54 mutants, both architectures): the first mutant of a shard built for
340 to 352 s on x86_64 and 255 s on aarch64, the second for 150 to 162 s and 121 s, and every
mutant ran its tests in 5 to 7 s. The lane summed 376 job minutes, 9 min 47 s wall.

The cost is the rebuild. `Swatinem/rust-cache` sets `CARGO_INCREMENTAL=0`, so no mutant of a shard
reuses the compile of the one before it, and a shard of two pays a package build for every pair.
ADR 0265 already made the tests one binary, so each build links once.

## Decision

- The `Run this shard` step alone sets `CARGO_INCREMENTAL: "1"`. A mutant after the first rebuilds
  the changed function's crate pieces and relinks `it`; nothing else in the workflow changes, so
  the cache main restores and the test lane's builds are untouched.
- A shard holds ten mutants: `MUTANTS_PER_SHARD: 10`, `MUTANTS_MAX_SHARDS: 30`,
  `MUTANTS_SHARD_CAPACITY: 10`, so a plan still fits 300 mutants and the matrix is at most 60 of
  GitHub's 256 jobs. The first build is paid once per shard, not once per two mutants.
- Unchanged: both architectures (ADR 0095), the 60% floor, the plan, the fail-closed verdict and
  the rule that the verdict reads main's copy of these settings (ADR 0098).

Rejected:
- Fewer test binaries per mutant: done by ADR 0265, one `it` binary; it is not enough alone, the
  remaining build is the package itself.
- Build only the binaries that can observe the mutated module: a mutant in `src/bin` is observed by
  that binary's unit tests, so a lib-and-`it` build would let it survive and fail the floor.
- A lane-wide `lld` or debug-info profile: `x86_64-unknown-linux-gnu` links with `rust-lld` by
  default on Rust 1.100, and a profile change re-keys every dependency in the restored cache.
- Keep shards of two and add runners: the build is paid per shard, so more shards cost more.

## What the frontier does

Google's mutation testing (Petrovic and Ivankovic, "State of Mutation Testing at Google", ICSE-SEIP
2018) mutates only changed lines of a change under review, shows survivors in the review, and
builds each mutant through Blaze with its remote cache and incremental actions, so one mutant costs
one affected action, not a package. Meta's ACH and Stryker's incremental mode reuse a prior run the
same way. Larry keeps the changed-lines plan and takes the reuse from `rustc` incremental
compilation inside one shard.

## Strategic plan

Mission line: replace Microsoft's GitHub and Azure DevOps path by 2027-03-21, which needs a CI the
Director can wait on and a compute bill under 50,000 minutes a month. Epic: the CI budget
(larry#307, larry#945); this is its mutation lane.

## Measurements

| run 48233106071, before | x86_64 | aarch64 |
|---|---|---|
| build, first mutant of a shard | 340 to 352 s | 255 s |
| build, second mutant | 150 to 162 s | 121 s |
| tests, each mutant | 5 to 7 s | 5 s |
| shard job, average | 465 s | 370 s |

The after numbers, from `mutants.out/outcomes.json` of the run on the pull request, are in its body.

## Consequences

- A shard of ten ends inside its 15-minute timeout only if a later mutant costs under about a
  minute; the pull request body shows the slowest shard. Reversed by: a shard cut at its timeout,
  which lowers `MUTANTS_PER_SHARD` and `MUTANTS_SHARD_CAPACITY` together.
- The first mutant of a shard still builds the package once; keeping that state between runs is a
  cache of incremental artifacts, which `rust-cache` removes on purpose, and is not done here.
