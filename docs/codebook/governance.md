---
type: Codebook
title: Larry codebook, governance
description: The governance part of CODEBOOK.md.
resource: /docs/codebook/governance.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: none
reviewed: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: governance

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `governance`, `governance::temp_paths`, | The governance test: the structural checker over the governed documents and its report (ADR 0010, ADR 0260); the temp-path rule: a process id names a temp directory only in the two test guards (`executor::sim_tree::scratch` and `tests/support/temp_dir.rs`), |
| `governance::temp_paths::snapshot`, | refused elsewhere in test code by parsing every source with `lgwks_ast` and judging one function item at a time, through any `use` path, alias, `self` import, glob or `::std` prefix; the roots are the workspace members read from the root `Cargo.toml` (`[workspace] members` read past its TOML comments (larry#611, |
| `governance::temp_paths::follow`, | ADR 0144), a trailing `*` glob, and the root `[package]`), so every member's `src` and `tests` are read, a missing root is a typed refusal naming it, and `#[path]` and `include!` modules are followed and inherit the test code that names them; a reader budget is refused by name and the walk never follows a symlink; |
| `governance::temp_paths::syntax`, | the checked parse runs on every source, unchanged trees and their verdicts are reused only within one workspace snapshot under a 16 MiB exact-byte cache in `temp_paths::snapshot`, changed bytes are reparsed and re-analysed, |
| `governance::temp_paths::uses` | the verdict pass only on a text holding `process` and a temp token and the follow pass only on one holding `#[path` or `include`, proved equal to the ungated report in `governance::sim_temp_gate` (larry#267, larry#293, larry#311, larry#415, ADR 0051, ADR 0061, ADR 0063, ADR 0109, ADR 0125); |
|  | `temp_paths::syntax` the per-function verdicts over the parsed tree, `temp_paths::uses` the names the file's `use` declarations bind (larry#293), `temp_paths::follow` the live-tree resolution of the cached follow names |
| `governance::documents` | The bounded load of the top-level documents and the `docs/` tree: 2 MiB a document, 4,096 documents and 16 MiB together, each read capped by the room left (larry#527, ADR 0178); split documents read whole (ADR 0015) |
| `governance::markdown` | Frontmatter, fences, local links and GitHub heading ids |
| `governance::inventory` | The R, D, E, C and axis inventories, traceability, cells, log drift, crash cases |
| `governance::error` | Every refusal that stops a check, printed in the Python checker's wording |
| `governance::receipts` | The reranker receipts' shape, SHA-256 (retained) or BLAKE3 (ADR 0013) |
| `governance::tracker` | The tracker test: the page rendered from `tools/tracker/tracker.json` |
| `governance::pyjson`, `governance::pystr`, | JSON printed as CPython's `json.dumps`; the CPython `str` semantics the messages need; the one bounded reader every governance read, a session's file read (larry#606) and the read of a brief's files (larry#617) call, holding the root and every directory with `lgwks_std::fs::capability::Dir`, |
| `governance::read` | opening the final component no-follow and non-blocking, judging the opened descriptor (regular, within the bound) and reading through `take(limit + 1)`, so a link or FIFO swapped in after the check is refused (larry#336, larry#359, ADR 0069, ADR 0074) |
| `governance::patterns` | Every checker regex, compiled once, searched as Python's `\w`, `\s` and `\b` read |
| `governance::sim_*`, `governance::tests`, | Seeded ports of the Python controls, parser references, bounds and two-root checks; the controls over a governed fixture tree the tests write for themselves, and the shipped tree read by `tests/repository_gates.rs`; `sim_governance` mutates documents in memory only (larry#270) |
| `governance::fixture` | and `sim_governance::sim_refusals` holds what its controls themselves refuse (larry#554); the adversarial sims of one module each: `governance::sim_sections`, `governance::receipts::sim_receipts`, `governance::temp_paths::sim_manifest` and `governance::tracker::sim_pages` (larry#554) |
