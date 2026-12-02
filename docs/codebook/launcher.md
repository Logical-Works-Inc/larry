---
type: Codebook
title: Larry codebook, library root and binaries
description: The library root and binaries part of CODEBOOK.md.
resource: /docs/codebook/launcher.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: library root and binaries

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `demo` | The effect-free DEMO session state behind `larry-demo`, out of the library root (larry#147, larry#872) |
| `lib`, `faults` | `replace_file` (the whole-or-nothing write) and `diagnose` (one stderr line); `faults` alone tells secondary faults: one typed event per fault, naming its state directory, on the `Faults` channel the settings own, standard error unless the TUI claims it (larry#515, ADR 0169) |
| `src/main.rs` | The `larry-demo` binary: the line-oriented JSON fixture driver over `Demo` (larry#147); nothing runs |
| `src/bin/larry.rs`, `src/bin/larry/governance_cli.rs`, `src/bin/larry/eval_cli.rs`, `src/bin/larry/floor_cli.rs` (`larry floor`, ADR 0215), | The `larry` launcher: the one `COMMANDS` table each word dispatches from (ADR 0065), the split terminal, `mcp` (and `mcp add|list|remove`), `acp`, `model`, `route`, `exec`, `limits`, |
| `src/bin/larry/withdraw_cli.rs` (`larry withdraw`, larry#772), `src/bin/larry/code_cli.rs` (`larry code`, ADR 0232), `src/bin/larry/serve_cli.rs` (`serve`, | `verify`, `key`, `mascot`, `mutants`, `floor`, `withdraw`, `code`, `serve`; `governance_cli` the `governance` and `tracker` runs and their typed refusal; |
| `serve key`, `serve revoke`, `serve provision`) | `eval_cli` the `eval` run, its card and its typed refusal (ADR 0101) |
| `src/bin/larry-local-ci.rs` | `cargo local-ci`: every gate in AGENTS.md order, then an atomic receipt under `--receipts`, `LARRY_STATE_DIR` or `target/local-ci`, only when the head held still across the lanes (ADR 0138); invalid state paths are typed; driven by `tests/local_ci_journey.rs` over stub lane programs |
