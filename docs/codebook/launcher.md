---
type: Codebook
title: Larry codebook, library root and binaries
description: The library root and binaries part of CODEBOOK.md.
resource: /docs/codebook/launcher.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: none
reviewed: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: library root and binaries

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `demo` | The effect-free DEMO session state, out of the library root (larry#147, larry#872); the domain only, no binary (ADR 0260) |
| `lib`, `faults` | `replace_file` (the whole-or-nothing write) and `diagnose` (one stderr line); `faults` alone tells secondary faults: one typed event per fault, naming its state directory, on the `Faults` channel the settings own, standard error unless the TUI claims it (larry#515, ADR 0169) |
| `src/bin/larry.rs`, `src/bin/larry/floor_cli.rs` (`larry floor`, ADR 0215), | The `larry` launcher, the package's one installed binary (ADR 0260): the one `COMMANDS` table each word dispatches from (ADR 0065), the split terminal, `mcp` (and `mcp add|list|remove`), `acp`, `model`, `route`, `exec`, `limits`, |
| `src/bin/larry/withdraw_cli.rs` (`larry withdraw`, larry#772), `src/bin/larry/code_cli.rs` (`larry code`, ADR 0232), `src/bin/larry/serve_cli.rs` (`serve`, | `run`, `verify`, `key`, `floor`, `withdraw`, `task`, `code`, `restore` (`restore_cli.rs`, larry#1052, ADR 0269) and `serve`; the repository gates are tests, not words (ADR 0260) |
| `serve key`, `serve revoke`, `serve provision`) | the three serve verbs and their keys, roots and refusals (ADR 0054) |
