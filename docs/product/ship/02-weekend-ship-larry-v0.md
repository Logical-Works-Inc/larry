---
type: Checklist
title: Larry ship checklist, Weekend ship: Larry v0.1, the executor
description: The Weekend ship: Larry v0.1, the executor lines of the ship checklist; each shipping PR ticks its own line.
resource: /docs/product/ship/02-weekend-ship-larry-v0.md
tags: [larry, plan, checklist, ship]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: lines moved from docs/product/SHIP.md word for word, larry#871}
status: live
stale_after: 2026-12-16
sources: [/docs/product/SHIP.md, larry#871]
---
# Ship checklist: Weekend ship: Larry v0.1, the executor
## 1. Weekend ship: Larry v0.1, the executor (#114, umbrella #71)
- [x] First merge after the flip runs CI on `ubuntu-latest` and is green: PR #126, rust, simulation, e2e/journey, governance and docs-check all passing on hosted runners.
- [x] #83 model client to 9router on `lgwks_std::http`, `json`, `retry`. Proof: drives the mock endpoint; typed errors on timeout, 429 and malformed body: PR #127, `larry model` ships it; 16 client cases over 64 seeds and 8 binary journeys, 568 tests in 10.0 s; `larry model` p50 6.4 ms, p99 12.4 ms (32 runs, mock).
- [x] #85 executor workspace and process control. Proof: kill -9 of the executor leaves no orphan process group; the origin tree is byte-identical after a hostile command: PR #130, `larry exec` ships it; 7 binary journeys and 3 unit sims, 582 tests in 10.4 s;
  - `larry exec` p50 70.8 ms, p99 74.5 ms (32 runs, debug). #828 (part 1 of #825) `larry code` runs a program the model wrote in a bounded sandbox with no file, network or clock (ADR 0232): PR #850, there was no sandbox before, so its sim did not build; on oracle 200 runs of `return 1+1` took p50 135 ms, p99 198 ms, peak RSS 17 MiB.
- [x] #86 signed receipts over the journal (ed25519). Proof: a tampered receipt is refused; a denied run never reports success: PR #134, `larry verify` and `larry key` ship it; 6 binary journeys and 5 unit sims, 598 tests in 11.0 s; verify p50 4.6 ms, p99 5.0 ms against a rerun at p50 64.7 ms (32 runs,
  - debug). #701 a receipt seals the journeys it ran and the numbers measured before and after, and `larry verify` derives them again (ADR 0179): PR #709, 86 mutants planned on the changed lines and 260 of 260 focused tests pass on oracle after merging main. #710 only a caught or missed mutant on an added line counts,
  - read from the outcomes file the task's command writes (ADR 0179): PR #721, 37 mutants planned on the changed lines and 327 of 327 focused tests pass on oracle after merging main. #711 a repository sets a proof floor and a run under it is rejected (ADR 0215): PR #725,
  - 62 mutants planned on the changed lines and 162 of 162 focused tests pass on oracle. #503 a receipt is sealed over RFC 8785 bytes and `larry verify` builds no tree before the seal holds (ADR 0236): PR #854, the RFC's sorting vector was refused before, peak RSS on a 207,334,633 byte report 647,988 KiB before and 446,248 KiB after,
  - p50 1.38 s and 2.01 s there (oracle, 32 runs, dev profile).
- [x] #123 wire `larry_submit_task` to the executor. Proof: `tests/mcp_stdio_journey.rs` runs one task against the mock model and verifies its receipt: PR #140, 8 seeds replayed to one trace and diff, every fault refused unsealed, 607 tests in 11.4 s; submitted task p50 108.1 ms, p99 148.3 ms (16 runs, debug, mock). #506 a running task never blocks `ping`,
  - a cancel or another request (ADR 0165): PR #678, through the binary on oracle `ping` under a running task p50 23 us, p99 121 us over 500, and a cancel kills the command group and answers `task_cancelled` in 28 ms.
- [x] #87 matched task set, Claude alone against Claude plus Flash. Proof: cost per accepted task, acceptance rate, p50/p95/p99 and peak RSS printed for both arms: PR #141, `larry eval` ships it; 5 binary journeys and 5 unit sims, 617 tests in 12.1 s; matched-v1 on the mock p50 97.8 ms, p99 114.9 ms per task, peak RSS 12.1 MiB (debug); scored runs are #95.
- [x] #142 README lists the shipped doors and the v0.1.0 install line (part of #124): docs-check green. #124 v0.1.0 release with #87's numbers: tag on c98062a, prerelease notes carry #87's card; clean `cargo install --tag v0.1.0 --locked` in 28.5 s, `larry mcp` answers `server/discover` (exit 0, peak RSS 7.7 MiB). #856 v0.2.0, the version bump: PR #857,
  - `larry mcp` built on oracle names 0.2.0 as its `serverInfo` version, where the package said 0.1.0 before, and the new README tag control failed at v0.1.0 and passes at v0.2.0; the tag, the prerelease and the install from the tag follow the merge and are NOT RUN here.
