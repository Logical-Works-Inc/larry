---
type: Checklist
title: Larry ship checklist, Human frontend
description: The Human frontend lines of the ship checklist; each shipping PR ticks its own line.
resource: /docs/product/ship/09-human-frontend.md
tags: [larry, plan, checklist, ship]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: lines moved from docs/product/SHIP.md word for word, larry#871}
status: live
stale_after: 2026-12-16
sources: [/docs/product/SHIP.md, larry#871]
---
# Ship checklist: Human frontend
## 8. Human frontend (#241; Director 2026-11-16: "in tui, then Mac app then iOS and android apps")
- [x] #238, #239 bare `larry` is a split terminal that asks before every command (ADR 0045): PR #240, 923 tests; first paint 32.6 ms, keystroke p99 4.3 ms, idle 0 bytes, peak RSS 11.7 MiB (debug, 120x32). Director: "lock it in for now". #605 a pasted CR, CR LF or LF is one line break, on the composer and in the sent task (ADR 0146): PR #616,
  - the 256-seed sim and the PTY journey failed before, 170 of 170 focused tests green on oracle after. #521 no command is approved unread (ADR 0152): PR #633, a 40-row command on 80x24 takes no yes until every row was painted; 3 sims failed before, 240 of 240 focused tests green on toronto after. #522 a quit restores the screen,
  - cancels the command and the model call and waits at most 5 s (ADR 0157): PR #658, the mid-model-call journey failed on toronto after 30.5 s before, and 10 runs there after leave the shell mid-call in p50 62 ms, max 142 ms, mid-command in p50 81 ms, max 326 ms. #523 a paint wraps only what changed and a paste is read to a bound (ADR 0166): PR #681,
  - 40 repaints of 512 full entries went p50 4.38 s to 66 us and peak RSS 201,552 to 41,424 KiB on toronto; a key over a 720 KiB transcript echoes in p50 1.2 to 2.0 ms, 165 to 178 ms before, on oracle. #799 the composer's cursor is on the cell of its character at widths 1 to 200 (ADR 0216): PR #806,
  - the seeded sim failed on main's composer at width 1 before, 217 of 217 composer, terminal, ADR and checklist tests pass on oracle after, 4 of 4 judged mutants killed.
- [x] #242 Esc ends a running command: PR #250, Esc to "Interrupted" 103 ms (one sample). #243 commands run isolated, Seatbelt or Landlock, no `model.command` (ADR 0046): PR #251, origin byte-identical after an approved write outside; per command p50 3 ms open, 8 ms confined (30 samples, macOS debug). #498 every command is confined by default,
  - with the network closed (ADR 0182): PR #723, 4 of 4 journeys failed on main's code and pass after, 151 of 151 focused tests green on oracle, one-command `exec` p50 118.6 ms confined and 109.5 ms open (20 runs, test profile). #499 every command runs under its tenant's limits row, rlimits and, where delegated, a cgroup (ADR 0181): PR #719,
  - in a delegated scope on oracle a 10 GiB write stops at 64 MiB, a 10 GiB allocation peaks at 268435456 bytes and a fork bomb ends at 64 tasks.
- [x] #245 the PTY journeys on macOS in CI (ADR 0048): PR #254, `e2e/journey (macos-latest)` green in 2m21s; probe input p50 1.9 ms, p95 2.5 ms, p99 5.3 ms (20 samples), RSS 8,208 KiB.
- [x] #244 the artifact pane shows the task's diff, output and receipt (ADR 0047): PR #253, 13 pane sims (256 hostile seeds), journey at 120x32 (the pane opens at 108 columns) shows the diff before the folder changes.
- [x] #252 the pane streams a running command's output (ADR 0129): PR #529, 4 KiB callback chunks, 64-event shed count, 512-row pane ring; a PTY journey shows the first line before the FIFO releases the second. #552 the deadline and FIFO flakes wait on their events (ADR 0130): PR #571, ceiling 200/200 in 364.4 s and pane 200/200 in 177.2 s on toronto.
- [x] #262 queue a message while a task runs, /ps and /stop for background commands (ADR 0128): queue part PR #562, 5 sims and 1 PTY journey green on Toronto, queue bound 8; PR #547, 20 sims and 2 PTY journeys green on Toronto, 16 jobs with 5-line tails. #784 Enter runs a completed popup row and the arrows walk past a recalled slash command (ADR 0204):
  - PR #787, the sim and the PTY journey failed before, 218 of 218 terminal tests pass on oracle after. #810 Down past the newest history entry gives the typed draft back (ADR 0222): PR #812, the sim and the PTY journey failed before, 198 of 198 terminal tests pass on oracle after,
  - 1 of 1 mutants killed. #573 bare `larry` ends with its terminal and every test child is guarded (ADR 0139): PR #593, 78 tests green on toronto; on the old driver the closed-terminal journey left its orphan past 30 s. #726 (part of #685) `larry mcp add`, `list` and `remove` keep the MCP servers a person added, per tenant (ADR 0200): PR #747,
  - the CLI journey failed before, and of 40 adds racing 16 were written and 24 refused at the bound. #704 part 1 of #684 (part of #263), `/init` proposes an `AGENTS.md` with the folder languages as a diff the person applies, with no model call (ADR 0180): PR #707, `/init` to the review on 1,002 files p50 315 ms, p95 327 ms, p99 332 ms,
  - sampled peak RSS 11,448 KiB (debug, oracle, 20 samples, load 14 on 4 cores). Part 2, `/init` adds the build and test commands the manifests declare (larry#705, ADR 0180): PR #717, on 1,002 files p50 324 ms, p95 431 ms, p99 624 ms, sampled peak RSS 12,336 KiB (debug, oracle, 20 samples, load near 11 on 4 cores). #795 (part of #686)
  - a session sends the model the `.agents/skills` of the folder and the person, and `/skills` turns each off per tenant (ADR 0217): PR #811, the PTY journey failed on main's source before, 435 of 435 focused tests pass on oracle after. #685 `/mcp` lists each stored server with its tools, under the tenant's limits,
  - and one that does not answer within 10 s is down while keys are answered (ADR 0214): PR #754, the PTY journey failed before, 10,070 ms listed one hung and two healthy servers on oracle, and a listed server saw 1,048,576 open files without the limits row and 4,096 with it.
  - On macOS, ending a server that had exited waited 5.04 s until its leader was reaped before its group was signalled.
- [x] #586 part 1 of #277, anchored edits with a content-hash precondition (ADR 0136): a session reads a file and its BLAKE3 digest after a yes: PR #597, 164 session and journey tests green on toronto, 51 mutants.
  - Part 2 (#606, ADR 0136), the anchored edit that refuses a stale digest and a read that stops one byte past its bound: PR #614, 285 focused tests green on toronto, 83 mutants. Part 3 (#624, ADR 0136), `apply_patch` over at most 16 files, all or none: PR #637, 296 focused tests green on oracle before the merge with #589,
  - about 83 mutants. #695 a patch rollback gives files back by digest and keeps a file written since (ADR 0163): PR #700, the sim failed on seed 0 before, 92 of 92 focused tests green on oracle after, 2-file patch p50 12.1 ms before and after, 16 files 103.7 to 108.3 ms. #696 (#640)
  - a patch cut by a kill is undone by the next start from a record in `executor.db` (ADR 0163): PR #708, the kill journey failed before, 113 of 113 focused tests green on oracle after, 2-file patch p50 13.4 to 22.8 ms, 16 files 103.5 to 108.2 ms. #617 the model step reads a brief's files through the same bounded reader,
  - so a file grown after its stat is refused (ADR 0136): PR #623, 105 of 105 focused tests green on toronto.
- [x] #256 sessions that persist, with `/resume`, `/fork`, `/rename`, `/new`, `/export` and `/recap` (ADR 0133). Proof: kill -9, then resume, through the shipped binary. Part 0, the paint split: PR #582. Part 1 (#578, ADR 0133), the row the driver holds: a PTY journey kills -9 and reads the row back: PR #599, 97 focused tests green on oracle.
  - Part 2 (#603, ADR 0133), `/resume`, `/new`, `/fork`, `/rename`: a PTY journey kills -9, resumes the transcript and pane and forks it: PR #607, 10,000 sessions list p99 49.7 ms and 14,544 KiB RSS through the debug binary, 203 focused tests green on oracle. Part 3 (#609, ADR 0133), `/export` and `/recap`:
  - the journey writes the session inside the folder and refuses a link, a climb, `.git` and an overwrite, and after a kill -9 mid-export the name holds no part of a file and the next `/export` succeeds: PR #613, `/export` p99 101.0 ms and 11,612 KiB RSS through the debug binary on oracle (p99 102.2 ms before the atomic write),
  - 85 focused tests green on toronto. #639 the kill-mid-export journey is killed at a fixed byte, never on a clock (ADR 0156): PR #655, 50 of 50 on oracle with 16 busy loops on 4 cores (0 of 6 before), 0.6 s a run. #656 a turn that changed nothing writes nothing to the session row (ADR 0161): PR #668,
  - 20 keys in a 3.9 MB session wrote the row 20 times before and 0 times after, key echo p50 340.7 ms to 256.7 ms through the binary on oracle.
- [ ] #247 Mac app over the same app state. Proof: approve, decline, Esc, kill -9 through the shipped app, with p50/p95/p99 and peak RSS.
- iOS and Android: #115 in section 4, after #90 and #247.
