---
type: Codebook
title: Larry codebook, serve
description: The serve part of CODEBOOK.md.
resource: /docs/codebook/serve.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: serve

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `serve`, `serve::error`, `serve::observe`, `serve::tls` | `larry serve`: the address, any one over TLS with a certificate and else loopback only (larry#505, ADR 0192; the estate's `App::serve_tls` since larry#930, ADR 0264; larry#728, ADR 0188), tenant keys, the snapshot a SIGHUP reloads, |
|  | the routes on `lgwks_runtime::app`, the stop signals; its typed refusals (ADR 0021, 0022, 0040); `tls` reads the certificate and key into the estate's `Tls`; |
|  | `serve::keys` the tenant-name rule, `serve key` minting and `serve revoke`, the key shown once and stored only as its digest (larry#89, ADR 0022, larry#210, ADR 0040) |
|  | `observe` the event line and count for each refused bearer, each answer the app edge writes (heard through `App::observe`) and each reload, each tenant's metrics, the host's totals line and the one bounded writer thread (larry#727, larry#504, ADR 0021, 0022, 0040, 0189) |
| `serve::signals`, `console` | what stops the host and wakes its look: the signals of a Unix system, and in `console` the five stop events of a Windows console, which `tui::stop` waits for too (larry#1091, ADR 0275) |
| `serve::watch` | the running host's look at its store's file and log each second, which ends the keys of a store put back under it; simulated in `sim_watch.rs` (larry#1052, ADR 0269) |
| `serve::reloads` | the thread that reads the keys at SIGHUP, after that look, and again after a failed read, with the pause between reads and which errors pass (larry#1085, ADR 0269), and on Windows after a key command; simulated in `sim_reloads.rs` (larry#1091, ADR 0275) |
| `serve::requests` | the answers counted by route template and status, with the `request_seconds` histogram and the p50, p95 and p99 its buckets give, one for the host and one a tenant (larry#504) |
| `serve::submit` | `POST /t/{tenant}/tasks`: the offer and the task read from the body, the refusals before the executor opens, the running caps per tenant and host, the run through the executor's remote door on the command pool and the sealed report as the answer; its seeded sims in `sim_submit.rs` (larry#835, E47, ADR 0228) |
| `serve::submit` cancel | `POST /t/{tenant}/tasks/cancel` derives that tenant's keyed run id from the submitted document and marks it through the one withdrawal fence `larry withdraw` uses (larry#837, ADR 0262) |
| `serve::receipts` | `GET` and `POST /t/{tenant}/receipts` and `POST /t/{tenant}/receipts/read`: a tenant's kept sealed reports listed newest first in pages of 100 and read by task id from the ledger rows, another tenant's id answered as an unknown one; asks of the `serve::submit` door, their seeded sims in `sim_receipts.rs` (larry#836, ADR 0237) |
| `serve::workspace` | `GET` and `POST /t/{tenant}/workspace`: the tenant's work board projected from the ledger's live rows and a Continue through the runtime's one coordinator, answered `awaiting_dependency` by the absent owner; one view generation a keyed tenant (larry#484, ADR 0258) |
|  | a changed read is a teardown; proved over the shipped binary in `tests/serve_journey/workspace.rs` |
