---
type: Codebook
title: Larry codebook, mascot, mutants and rerank
description: The mascot, mutants and rerank part of CODEBOOK.md.
resource: /docs/codebook/tools.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: none
reviewed: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: mascot, mutants and rerank

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `mascot`, `mascot::webp`, `mascot::sim` | The mascot gate: the one pixel grid, its SVG, preview and pet package (ADR 0014); the lossless VP8L encoder of the pet spritesheet (RFC 9649), seeded round trips, the SVG check. `tests/repository_gates.rs` runs it; it is no subcommand (ADR 0260) |
| `mutants`, `mutants::read`, `mutants::fetch` | The mutation lane's one verdict: run by `mutants-verdict.yml` on `workflow_run` through the `the_workflow_judges_the_downloaded_run` test from main's build; main's floor and caps, the floor per architecture, where an architecture with no viable mutant fails (larry#519), parity and its typed fail-closed refusals; |
|  | `mutants::read` the plan, outcomes, jobs and artifact directories, each file through `governance::read` (larry#387, ADR 0098); `fetch` completes a download cut at one page of 100 artifacts: in the verdict job (`REPO`, `RUN_ID`) it asks `gh run download` for each artifact the plan names and the download lacks (larry#463) |
|  | a test names the run and its `gh` through `mutants::Source` instead of the environment (larry#903) |
| `rerank`, `rerank::qwen`, `rerank::sim` | The local reranker (feature `rerank`): one ranked request and its create-exclusive receipt (ADR 0013), and the pinned Qwen3 reranker on Candle with its tokenizer and seeded ports. No binary (ADR 0260) |
