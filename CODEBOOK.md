---
type: Codebook
title: Larry codebook
description: Module map, owners and invariants for the Larry workspace.
resource: /CODEBOOK.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-07}
verified: {by: claude-code, method: read of each crate root and module declaration, 2026-11-19}
status: public-alpha
stale_after: 2026-12-06
sources: [src/contracts.rs, src/runtime.rs, src/lib.rs, INVARIANTS.md]
---

# Codebook

Rules live in `INVARIANTS.md` with their tests; decisions in `docs/adr/`. Each module has one owner.

Each organ's rows are in one part under `docs/codebook/`, read with this index as one document
(larry#763, ADR 0205). A new row or module-map bullet goes into its organ's part; a new organ is a new
part, linked here. A seeded sim file is named in the row of the module it drives.

- [contracts](/docs/codebook/contracts.md): `larry::contracts`, a module of the one crate (ADR 0253)
- [runtime](/docs/codebook/runtime.md): `larry::runtime` (ADR 0253): the tick, the journal, its file, what a record holds, the rewrite of that file, the answers of retired runs
  - the one Continue coordinator every surface shares, and the per-tenant budget map bounded by tenants with tracked runs (larry#864)
- [executor](/docs/codebook/executor.md): `larry exec`, terminal sessions and their skills, each effect gated (ADR 0201), the sealed report and its RFC 8785 bytes (ADR 0236), a person's withdrawal of a run, the ledger and its store connections reused per store (ADR 0252), the work board, confinement and the code mode sandbox; a session's drafts reach the person as the model writes (ADR 0239);
  - a cut output is read back by its ref and compaction keeps pinned facts (ADR 0240); `embed::run` and `larry run` for another product (ADR 0241); a session's checkpoint before every step and `larry task` (ADR 0244); the recovery window by attempts (ADR 0247); the work board projected from the ledger's live rows; the adoption marks of gone state directories are pruned boundedly (ADR 0256)
  - a dead run's evidence a row of the store under the tenant's row, byte and day quota (ADR 0257)
- [model](/docs/codebook/model.md): the client, its routes and the wire of each kind, tool calls on all three (ADR 0238), every reply streamed and gathered per kind in `model/stream.rs` (ADR 0239)
- [tui](/docs/codebook/tui.md): the terminal, its frame, the composer and its cursor, sessions and the workspace a person continues
- [mcp and acp](/docs/codebook/mcp-acp.md)
- [serve](/docs/codebook/serve.md): `larry serve`, its tenant keys, the tasks a tenant submits, the receipts it reads and the workspace it continues over HTTP, what the host says and counts about each answer, and its TLS, ended by the estate app edge's `App::serve_tls` (ADR 0264)
- [eval](/docs/codebook/eval.md)
- [governance](/docs/codebook/governance.md)
- [mascot, mutants, junit and rerank](/docs/codebook/tools.md): `larry junit check` judges the one test run's report for the CI checks (ADR 0265)
- [library root and binaries](/docs/codebook/launcher.md): the root, the `demo` fixture module behind `larry-demo` (larry#872) and every binary
- [shared test support](/docs/codebook/test-support.md)
