---
type: Codebook
title: Larry codebook, mascot, mutants and rerank
description: The mascot, mutants and rerank part of CODEBOOK.md.
resource: /docs/codebook/tools.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: mascot, mutants and rerank

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `mascot`, `mascot::webp`, `mascot::sim` | `larry mascot`: the one pixel grid, its SVG, preview and pet package (ADR 0014); the lossless VP8L encoder of the pet spritesheet (RFC 9649), seeded round trips, the SVG check |
| `mutants`, `mutants::read`, `mutants::fetch` | `larry mutants verdict`: the mutation lane's one verdict, run by `mutants-verdict.yml` on `workflow_run` from main's build; main's floor and caps, the floor per architecture, where an architecture with no viable mutant fails (larry#519), parity and its typed fail-closed refusals; |
|  | `mutants::read` the plan, outcomes, jobs and artifact directories, each file through `governance::read` (larry#387, ADR 0098); `fetch` completes a download cut at one page of 100 artifacts: in the verdict job (`REPO`, `RUN_ID`) it asks `gh run download` for each artifact the plan names and the download lacks (larry#463) |
| `junit` | `larry junit check <report> <label> <binary id> <name prefix>`: whether every test of one set passed in the `test` job's nextest JUnit report, which `simulation` and `e2e/journey` read instead of running the tests again; read through `governance::read`, bounded, and a missing, cut, repeated, miscounted, foreign or empty report is a typed refusal (larry#945, ADR 0265; `sim_junit_reports`) |
| `rerank`, `src/bin/larry-rerank.rs` | `larry-rerank` (feature `rerank`, one ranked request and its printed receipt): the request, its bounds, the ranking and the create-exclusive receipt, whole by link; its revision is the snapshot label, not a weights digest (larry#340, ADR 0013) |
| `rerank::qwen`, `rerank::sim` | The pinned Qwen3 reranker on Candle and its tokenizer, feature `rerank` only; the seeded ports |
