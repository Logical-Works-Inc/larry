---
type: ADR
title: "ADR 0254: RSS samples read the process's own counters"
description: Why the suite's RSS probes read /proc on Linux instead of spawning ps per sample.
resource: /docs/adr/0254-rss-samples-read-process-counters.md
tags: [larry, adr, tests, performance, suite-budget]
generated: {by: opencode-worker, at: 2026-12-07}
verified: {by: opencode-worker, method: open_work benchmark and sim_runtime_lifetime on toronto, 2026-12-07}
status: proposed
stale_after: 2027-06-07
sources: [larry#415, larry#269, larry#224, Linux proc_pid_status(5)]
---

# 0254: RSS samples read the process's own counters

Status: proposed, 2026-12-07 (larry#415).

## Context

The suite sat at 87.8 to 92.9 s wall on toronto (8 cores) against the 90 s
budget, with 3,136 tests. The benchmark and the 100,000-run sims sample peak
RSS per step: `measure()` spawned `ps -o rss=` per sample (576 spawns in the
benchmark), and `resident()` spawned one per 1,000 runs. MEASURED on toronto
with a probe test: one `ps` spawn costs 17 ms on the loaded box, so the
benchmark paid about 10 s and each 100,000-run sim about 1.7 s of pure
measurement overhead. The p50 numbers the benchmark prints were never touched
by the spawn; only the wall was.

## Decision

- `support::rss_kib(pid)` reads `/proc/<pid>/status` (`VmRSS`, already in
  KiB, the same unit `ps rss` prints) on Linux, and spawns `ps` where there
  is no `/proc`. A gone process is an error, as before.
- The benchmark's probe and `resident()` use it; `support/ps.rs::sample`
  stays for the journey probes that need CPU seconds too (2 spawns each).
- The four tests that finished last on every measured run start first under
  the priority-100 override (larry#895's mechanism): the sealed-intent
  compile-fail proof, the one-door fill, the concurrent-tenants serve sim
  and the governance latency check.

## Consequences

- MEASURED on toronto, same host, warm builds: the benchmark 29.1 s to
  20.8 s in the suite and 33.8 s to 11.0 s alone; the 100,000-run sims
  about 2 s each faster, matching 100 spawns saved; 3,136 tests in 87.8 s
  to 3,179 in 86.7 s, 0 failed and no seeds, cases or assertions cut.
- Rejected: making submit or the journal cheaper per command: a command
  costs about seven spec'd journal facts plus estate canonical JSON, a
  diffuse total with no safe lever. Rejected: prioritising every slow test:
  the estate measured that at 134 s of oversubscription. Rejected: cutting
  samples, seeds or cases: the issue bans it.
- A measurement that would reverse this: a run whose printed peak RSS or
  p50 differs past noise from the `ps` era at the same load.

## Frontier and strategy

No frontier equivalent exists: nextest and CI harnesses do not sample RSS
per test step, and container runtimes read the same kernel counters this
change reads. It serves the mission's gate budget directly: every suite
second saved compounds across all workers and CI, and the suite must stay
under 90 s while the test count grows.
