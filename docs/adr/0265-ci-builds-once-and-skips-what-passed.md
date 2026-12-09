---
type: ADR
title: "ADR 0265: CI builds the suite once, runs it once and skips rows whose inputs passed"
description: Why the 122 integration targets become one binary, simulation and e2e/journey read one JUnit report, and a row whose inputs passed on main does not run again.
resource: /docs/adr/0265-ci-builds-once-and-skips-what-passed.md
tags: [larry, adr, ci, nextest, junit, cache, speed]
generated: {by: claude-code, at: 2026-12-08}
verified: {by: claude-code, method: nextest ci profile on the Toronto box, clippy -D warnings, tests/ci_fallback_job.rs and tests/junit_journey.rs, 2026-12-08}
status: proposed
stale_after: 2027-03-08
sources: [larry#945, larry#307, larry#339, larry#245, docs/adr/0048-macos-journeys-run-seatbelt.md]
---

# 0265: CI builds the suite once, runs it once and skips rows whose inputs passed

Status: proposed, 2026-12-08 (larry#945). Accepted when the receipt below is filled in.
Approved-By: AskUserQuestion PENDING (the lead holds the id)
Director answer: "Skip rows whose inputs passed (Recommended)"

## Context

The Director, on the CI wall time: "WHY IS CI RUNNING FOR SO LONG. THIS IS NOT AN ACCEPTABLE
OUTCOME. ALL CI SHOULD BE FAST, EFFICINET AND META CHECKING WHERE POSSIBLE TO SAVE TIME." and "I
WANT ENTIRE CI TO BE UNDER 5 MINUTES IDEALLY".

Measured on main before this change: the `test` job ran 431 to 564 s, its nextest step 6.8 min.
`simulation` and `e2e/journey` each compiled and linked the same tests again, because the package
had 122 integration targets and every target is its own link. A lane that selected `sim_` or
`e2e_journey` rebuilt a different set of binaries than `test` had, and a docs-only change ran every
row anyway.

## Decision

- Every integration test is a module of one binary, `it` (`autotests = false`, one `[[test]]`).
  `tests/it_root.rs` refuses a top-level `tests/*.rs` that `tests/it.rs` does not load, so a new
  target cannot return. Shared support modules are declared once at the root of `it`.
- `test` is the one build and the one run: `cargo nextest run --workspace --locked --profile ci`.
  The profile writes `target/nextest/ci/junit.xml`; the job uploads it with the `larry` binary.
- `simulation` and `e2e/journey (ubuntu-latest)` keep their check names and run nothing. Each runs
  `larry junit check <report> <label> <binary id> <name prefix>` over the report. It passes only
  when the set holds a test and every test of it passed; a missing, linked, oversized, cut,
  repeated, miscounted or foreign report is a refusal (fail closed). When `test` did not end
  success, both end red, because a skipped required check would read as a pass.
- `e2e/journey (macos-latest)` stays a real run: it proves Seatbelt and the BSD PTY path that no
  Linux report holds (ADR 0048).
- A row skips when its inputs already passed. `keys` hashes each class's tracked files: `build`
  (what the compiler reads), `suite` (the whole tree), `lock` (the lockfile, policy and the day).
  A lookup-only `actions/cache/restore` per row reports a hit and downloads nothing. Only a
  passing row on a push to main saves a record, so a pull request never makes a tree look green
  to the next. A skipped row ends success under its own name; an empty key, a failed lookup or a
  missing record runs the row.
- `advisories` installs the prebuilt `cargo-deny` release from a pinned `taiki-e/install-action`,
  not a source build. `sim.yml` is deleted: its jobs live in `ci.yml`, where they can wait for
  `test`.

Rejected:
- Keep one target per file and share the build through the cache: 122 links remain, and the
  measured cost is the link, not the compile.
- Restore a record and trust it: a restore downloads the cache and a stale entry reads as green;
  the lookup-only form decides from the key alone.
- Skip every row on a green `test`: a docs change would still need the lint rows, and the record is
  per class so each class skips on its own inputs.

## What the frontier does

Bazel and Buck2 key a test result by the hash of every input and do not rerun a test whose key
has a recorded pass; Google runs presubmit on a remote cache and executors this way. Nextest's
own docs recommend one binary per package for link time, and the Rust compiler's and cargo's
own suites consolidate into a few binaries for the same reason. Microsoft's Azure Pipelines
offers test impact analysis for .NET only and bills by parallel job. Larry takes the hash-keyed
skip without a remote executor, on hosted runners, and keeps one build for every check.

## Strategic plan

Mission line: replace Microsoft's GitHub and Azure DevOps path by 2027-03-21, which needs a CI
the Director can wait on. Epic: the 5-minute CI budget (larry#307, larry#945); the mutation lane
is its sibling (larry#944).

## Measurements

| | Before | After |
|---|---|---|
| test targets | 122 | 1 |
| cold test compile, Toronto, 8 cores | 220 s | 78.6 s |
| nextest, 2,547 tests, Toronto | 6.8 min on a hosted runner | 139.9 s on the box |
| clippy `--all-targets -D warnings`, Toronto | not measured | 54 s |

The hosted per-job minutes and wall seconds of one pull request run, before and after, are in the
pull request body.

## Consequences

- A test file is a module: its `use`s name `crate::` modules, and a file loaded twice by `#[path]`
  is a `duplicate_mod` lint.
- `cargo test --test <stem>` is now `cargo nextest run -E 'test(/^<stem>::/)'`.
- A change to docs, tools or an unrelated workflow leaves the `build` key unchanged, so lint,
  rerank-lint, the Mac journey and (on its own key) advisories skip on a green record from main.
- `include_str!`, `include_bytes!` and `include!` of a path the build key drops are refused by
  `tests/ci_fallback_job.rs`.
- Reversed by: a measured case where a skipped row hid a red tree, or a hosted `test` job that
  cannot finish in five minutes even with its cache warm, which would split the one run by nextest
  partition.
