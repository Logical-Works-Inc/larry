---
type: Checklist
title: Larry ship checklist, Benchmarks
description: The Benchmarks lines of the ship checklist; each shipping PR ticks its own line.
resource: /docs/product/ship/06-benchmarks.md
tags: [larry, plan, checklist, ship]
generated: {by: claude-code, at: 2026-12-02}
verified: none
reviewed: {by: claude-code, method: lines moved from docs/product/SHIP.md word for word, larry#871}
status: live
stale_after: 2026-12-16
sources: [/docs/product/SHIP.md, larry#871]
---
# Ship checklist: Benchmarks
## 5. Benchmarks (#72)
- [x] #93 Terminal-Bench 2.0 Harbor adapter: `larry acp`, an ACP agent Harbor's generic `acp` agent drives (ADR 0035). Proof: a Harbor task through the shipped binary on the mock endpoint, rewarded by its verifier: PR #186. #512 a session shows its model the first 2 KiB and the last 6 KiB of each command stream with the count cut between (ADR 0168): PR #680,
  - for 1 MiB and then an error the model got 4,096 bytes and no error before and the error with the exact count after, 209 of 209 focused tests green on toronto after merging main. #712 (part 1 of #511) an `openai-chat` route takes native tool calls (ADR 0185): PR #724, the tool-call journey ended in `refusal` with nothing run before,
  - 253 of 253 focused tests green on oracle after merging main, first request 1,241 bytes in the JSON protocol and 2,495 with tools. #713 (part 2 of #511) an `anthropic-messages` route takes `tool_use` and answers with `tool_result` (ADR 0196): PR #748, the new sim failed on the code before (no tools sent), 252 of 252 focused tests green on toronto,
  - through `larry acp` on the mock, 16 runs, p50 295 ms and p99 637 ms for four model calls. #753 (first half of #715) the conversation keeps every call of a reply and compaction bounds turns (ADR 0211): PR #756, the new sim failed on the code before (two results went out as two user turns), 283 of 283 focused tests green on toronto. #715 (second half)
  - a reply's calls run in order, each behind its own ask, and every id is answered (ADR 0203): PR #785, the new sim failed on the code before (nothing in the batch ran), 165 of 165 focused tests green on toronto after merging main. #824 a batch that takes no step counts toward the three refused replies (ADR 0203): PR #826,
  - the new sim read 6 requests where the bound is 3 on main's source, 94 of 94 session and ACP tests pass on oracle. #716 (part 5 of #511) an `apply_patch` reply may reach 32 KiB (ADR 0219): PR #818, the shipped `larry acp` refused a 23,143-byte patch before and writes the 20,480-byte file after, said as a call and as an object;
  - Terminal-Bench before and after NOT RUN (#95). #714 (part 3 of #511) an `openai-responses` route takes `function_call` items and answers with `function_call_output` (ADR 0238): PR #879, the new sims failed on the code before (no tools sent, a reply's calls dropped),
  - 28 of 28 focused tests green on the Mac. #508 a session reply streams with each kind's prompt-cache hints, the client hears the model write before its step runs (ADR 0239): PR #880, the streamed sims failed before (no `stream`, no drafts),
  - `larry acp` hands Harbor each reply as `agent_thought_chunk` before its `tool_call`. #272 a cut output is kept under a ref that `read_output` reads by range, and compaction keeps a pinned block of files changed, the last passing check and open failures (ADR 0240): PR #881, the new sims failed before (no store, no tool, no pins),
  - a fact of turn 3 is in the request at turn 200 for every seed. #882 Larry embeds through `embed::run` and one `Host` trait, and `larry run` is its headless door (ADR 0241): PR #883, the journeys failed before (no `run` word),
  - the shipped `larry run` asks each step on stdin and applies the change only on a yes. #884 Larry is on crates.io as `lgwks_larry` 0.0.3 with `lgwks_larry_contracts` and `lgwks_larry_runtime` (ADR 0242): PR #885, the manifest test failed before (`larry-demo` 0.2.0),
  - `cargo package` builds each tarball from its own files. #872 the library target keeps the package's name, `lgwks_larry`, so an embedder adds the package with no rename and writes `lgwks_larry::embed` (ADR 0259): PR #936,
  - the manifest test failed on main's source (`[lib] name = "larry_demo"`), 3,200 tests green on toronto. #889 an embedder learns Larry from `docs/embedding.md`, which a test holds to every event `larry run` prints (ADR 0243): PR #890, the guide test failed before (no guide), and caught the `other` line. #886 a session writes one checkpoint row before every step,
  - and `larry task` lists and shows them (ADR 0244): PR #891, the halt-at-every-step sim failed before (no `task_checkpoint`), and a `larry run` killed with SIGKILL at its second ask leaves the first step's row.
- [ ] #94 Harness-Bench runner, model held constant across five harnesses. Proof: pass rate, cost per accepted task, p50/p95/p99, peak RSS per harness.
- [ ] #95 scored runs and the published comparison (spends model money).
- [x] #230 one prompt prefix per brief, cached tokens priced (ADR 0043): PR #231, 930 tests; errands-v1 over 9router, 8 OpenCode Go models, cache reads 570 ‰ kimi, 475 ‰ mimo, 183 ‰ minimax ([bench-cache](/docs/product/bench-cache.md)).
- [x] #232 the #209 leaf replayed on Claude Code Haiku and OpenCode DeepSeek V4.1 Flash: 8.75 M and 9.03 M prompt tokens, 983 ‰ and 965 ‰ cached, 0.579 USD and about 0.101 USD (ESTIMATE); DeepSeek's fix passes both falsifiers, Haiku's misses the submit path ([bench-harness](/docs/product/bench-harness.md)).
- [ ] #233 an Opus lead session replayed on both harnesses, 3 runs per arm, live prices. Proof: per-arm tokens, wall p50/p95, cost and the cross-check, printed in bench-harness.
- [x] #904 a change with binary files goes back whole: PR #906, polyglot Larry 42/82 to 79/82 live. #905 a toolchain reads the `lib` beside its `bin` (ADR 0249): PR #906, the kernel sim failed before (Operation not permitted).
  - The change goes back whole at any size, as Claude Code and Codex leave a folder (ADR 0251): PR #906, `sim_a_change_over_the_bound_goes_back_whole` failed before (Truncated), live Rust 1/24 with `target/` refused.
- [x] #910 `larry serve` reuses migrated store connections per store (ADR 0252): PR #916, the pool sims failed before (no `pool`); 10,000 submits on Oracle, p50 18.7 to 5.8 ms, p99 95 to 36 ms, wall 14.4 to 4.7 s, peak RSS 58 to 31 MiB, 0 errors.
- [x] #917 Larry ships as one crate, `lgwks_larry` with `larry::runtime` and `larry::contracts` (ADR 0253): PR #919, `the_runtime_and_the_contracts_ship_inside_the_one_crate` failed before (no `larry_demo::runtime`).
- [x] #948 a session reads a numbered window of a file and searches with native `grep` and `glob`, deterministic, bounded and confined (ADR 0267): PR #953, the search and session sims failed before (no `grep` or `glob` tool, a read cut at 4 KiB).
- [x] #559 a session ends verified only by a typed `finish` whose exact check ran last and passed after every change, confirmed after a checklist; `done` seals unverified (ADR 0268): PR #956, the gate and session sims failed before (no `finish` tool, no `verification`).
