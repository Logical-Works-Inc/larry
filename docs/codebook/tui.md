---
type: Codebook
title: Larry codebook, tui
description: The tui part of CODEBOOK.md.
resource: /docs/codebook/tui.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: `larry governance` printed `PASS: document structure and governance inventory` and `cargo nextest run -E 'test(/governance|ship|toolchain|readme/)'` passed 209 of 209, 2026-12-15}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: tui

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `tui`, `tui::mcp`, `tui::stop` | Bare `larry`: the terminal guard, key mapping and the drive loop over a real session; `mcp` the `/mcp` listing on its own thread, so keys are answered while a server is waited on, its servers ended when it is dropped (larry#685); a stdin that is no terminal is refused; |
|  | `stop` is the one watcher that ends the frame on SIGTERM, SIGHUP or end of input and the quiet stdin that lets the reader return (ADR 0045, ADR 0139, larry#573); `tui::sim_tui::driver` (`sim_driver.rs`) simulates the key map, the `~` path, the welcome lines and a refused start (larry#576) |
| `tui::sessions`, `tui::session_store` | `sessions` the stored snapshot, its bounds, name rule and how a typed target names one row, over the ledger's tenant-keyed `tui_sessions` rows (`executor::ledger::sessions`: one writer a row by its stamp), `session_store` the bounded transcript, the driver's row, adopted at start and saved after a turn, and `/resume`, |
|  | `/new`, `/fork`, `/rename` (larry#256, larry#603, ADR 0133) and hands `/skills` to `executor::skills` for its tenant and folder (larry#795, ADR 0217) |
| `tui::export` | `/export` writes the session as Markdown inside its folder, every model, command and person text fenced and marked, at most 4 MiB, never through a link or over a file, and under its name only once whole: a locked part file linked into place, the dead ones swept; `/recap` sums it with no model call; its seeded simulations are `sim_export.rs` (larry#609, ADR 0133) |
| `tui::app`, `tui::paint`, `tui::ask`, `tui::pending`, | The pure state: keys and session events in, effects and one frame out; no terminal, no clock; `paint` is the render half, reading the state through a borrowed `View` (larry#579); `ask` the one owner of the question's view: title, lossless command rows, the scroll window, the count of rows painted, answers and marker, |
| `tui::jobs` | a yes refused while unread, answered in `ask::answer` (larry#325, larry#521, ADR 0152; simulated in `sim_ask.rs`); the queue of 8 turns a run takes while busy and the 16 tracked background commands `/ps` lists with their last 5 lines, ended by `/stop` through the session's cancel path (larry#262, ADR 0128); |
|  | the quit words and hints around them live in `jobs`; the status row shows the newest line of the model's draft, its last 512 characters kept (larry#508, ADR 0239) |
| `tui::worker`, `tui::sim_tui::worker_panics` | `run_session`, or `run_init` for `/init` (larry#684), on its own thread; bounded 64-event and answer channels, with live output shed and counted when full and a model draft shed when full (larry#508); approve, decline, cancel, signal-stop, one join bounded to 5 s after the screen is restored (larry#522, ADR 0157); |
|  | a thread that panics ends its task as `Failed` naming the panic (larry#412) |
| `tui::buffer`, `tui::style` | The cell buffer, its diff and DEC 2026 frame, a cell holding a character and a mark tail only a combining mark allocates, its wire pinned by a digest in `tui::sim_tui::cells` (larry#415); reset-first SGR, widths, wrap, sanitize and the one-line sanitize with no flag |
| `tui::layout`, `tui::pane`, `tui::sim_tui::chat` | The phone-ratio chat column (44..64) and the artifact pane at 108+ columns; the pane's bounded Output, Diff and Receipt tabs, 512-row live stream ring and sanitized paint (larry#244, ADR 0047, ADR 0129); the chat/pane column sim reads the frame and holds that no chat text paints right of the pane's rule (larry#340) |
| `tui::cells`, `tui::rows`, `tui::composer` | Transcript entries drawn the Codex way; `rows` keeps each entry's wrap for one width, at most 32,768 rows off the screen, so a paint wraps only what changed (larry#523, ADR 0166, simulated in `sim_paint.rs`, measured in `paint_latency_tests.rs`); the multi-line composer, history, slash popup and the one-pass bounded paste; |
|  | a completed word and a recalled entry leave the arrows right, simulated in `sim_popup.rs` (larry#784); its rows, its cursor and the painted cell under the cursor are held in `tui::sim_parts::composing` (larry#799) |
| `tui::workspace` | `/work` and `/work continue <n>`: the frame's view of the tenant's live task rows and its Continue through the runtime's one coordinator, the same projection generation the serve host serves, answered `awaiting_dependency` by the absent owner; the driver reads the rows, the front projects, lists and continues; simulated in `tui::workspace_sim` (larry#484, ADR 0258) |
