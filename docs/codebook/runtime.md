---
type: Codebook
title: Larry codebook, runtime
description: The runtime part of CODEBOOK.md.
resource: /docs/codebook/runtime.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: runtime

## crates/larry-runtime (the deterministic tick)

| Module | Owns |
|---|---|
| `journal` | The bounded append-only authoritative record; `journal::durable` its `RecordJournal` file, group-committed (larry#75, ADR 0023); `journal::durable::record` what one record holds, the payload as it is behind the other parts, an older JSON body still read (larry#493, ADR 0234); |
|  | `journal::key` the `JournalKey` every record of that file is tagged under, checked before a byte is decoded; `Journal::adopt` the one read of a file written before records were keyed (larry#487, ADR 0193), simulated in `tests/sim_keyed_journal.rs`; |
|  | `journal::retired` the entries a journal lets go and the answers and spend that still refuse a retired run (larry#489); |
|  | `journal::retired::store` those answers as SQLite rows beside the file, one batch a retirement, sealed by a digest chain in the file, read by `Runtime::status`, and the one use of `lgwks_deps` SQLite in the runtime (larry#786, ADR 0220), simulated in `tests/sim_runtime_lifetime/answers.rs`; |
|  | `journal::durable::claim` which files this process holds or closed a moment ago, so an open outwaits a lock a forked child still has a copy of and nothing else (larry#1057, ADR 0023), simulated in `tests/sim_journal_fork.rs`; |
|  | `journal::durable::rewrite` the file written anew without them and renamed into place (larry#792, ADR 0210), simulated in `tests/sim_runtime_lifetime/file.rs`; the byte quota over the retained entries and the reserve new work leaves for the facts that finish admitted work, simulated in `tests/sim_runtime_lifetime/quota.rs` (larry#764, ADR 0202) |
|  | the byte quota counts what each retained entry holds: its payload, its causal citations and the fixed fields of its kind (identity, tenant, run or sequence, kind tag, digests), never an in-memory struct's size; simulated in `tests/sim_journal_quota.rs` (larry#869) |
| `payload` | The typed bodies of the closed event vocabulary, including each outcome's dispatch count (larry#182, ADR 0036) |
| `projection` | The fold, which judges each record against the folded state before applying it (larry#486, ADR 0199), operation-to-run and receipt indexes, effect phases, `has_run_receipt` answered from a run's own phases, each effect's recorded dispatch count and the replay report (larry#182, larry#216, larry#839) |
| `protocol` | E47 version and capability negotiation: the offer, its typed refusals, and the principal an offer names, `PrincipalIssuer` and the `PrincipalProof` only it makes (larry#488, ADR 0206) |
| `gate` | Admission and the `cap::Auth` proof every mutating reach presents (larry#77, ADR 0018) |
| `fence` (private) | Dispatch-time freshness on one `lgwks_runtime::broker` environment, and `effect_key`, the one key an intent derives (larry#76, ADR 0024); `fence::sim_broker` the seeded sims of a broker with no environment, a withdrawal racing the mint and the closing report (larry#664) |
| `owner` | The effect-owner trait; each mutating call carries and re-reads the checked `cap::Auth` with its exact required capabilities; unbound support is explicit; test doubles under `fixture` only (ADR 0120) |
| `consumer` | Bounded, tenant-scoped journal catch-up with explicit resync (E35), explicitly unshipped until `larry serve` owns a durable runtime journal route; the index extends on read, never on append (ADR 0121) |
| `error` | Every refused runtime operation |
| `runtime` | `TickReport`, stage 2 (admit, reserve, dispatch), indexed cancellation and per-tenant run counts, `restore`; |
|  | `runtime::settings` the `RuntimeSettings` every capacity, payload ceiling, skew bound, attempt bound, protocol range and lease, with their Cell 05 defaults and the one validation `Runtime::new` and `restore` apply (larry#212, ADR 0056, larry#216); `renew_validity` a new admission lease for a further effect (larry#768) |
| `runtime::instant` | The tick's one pinned instant and the live clock's epoch anchor (`live_clock`): `lgwks_runtime::clock` read as time since the Unix epoch (larry#74, #182) |
| `runtime::admission` | E28 durable admission before the acknowledgement, the pending set, safe-boundary promotion, nothing in memory before the sync (ADR 0025, ADR 0036); a submission naming no scope refused before a write, or before its run moves when a restore held it pending (larry#476); the per-run effect ceiling checked before the run advances, so effect N+1 writes nothing (larry#863) |
| `runtime::approval` | E30 durable questions and answers, the question book folded from the journal with each answer judged again against its journaled principal (ADR 0199), the approval gate (ADR 0027) |
| `runtime::display`, `runtime::boundary` | E65 display and admission on the real command path; `boundary` the grant a displayed effect was admitted under and its presenter, journaled with the intent and judged with the current policy before every mutating reach (larry#477) |
| `runtime::ingress` | `submit_protocol`, the one way a command enters the runtime: negotiate, tenant check, principal proof check and bounded backoff for new commands only, a used identity answered however full the set is (larry#491, ADR 0226), then durable admission (E47, larry#485, ADR 0184); `principal_issuer`, the one hand-over of the runtime's issuer (larry#488, ADR 0206) |
| `runtime::live` | Run and effect witnesses the journal does not carry; an effect closed as succeeded, failed or compensated keeps none, so stages 3 and 4, a correction's hold and a restore cost the open effects (larry#809) |
| `runtime::reconcile` | Stage 3 reconciliation and stage 4 cancellation, which walks the live table once for every cancelling run together (larry#839) |
| `runtime::reach` | The one owner reach: the warrant, the checked `cap::Auth` proof and required capabilities, the handoff re-check, owner proof read, call and count (larry#76, #77, #461) |
| `runtime::retry` | The retry decision on `lgwks_runtime::retry` over `fence::effect_key` (larry#78, ADR 0017) |
| `runtime::workspace` | The one Continue route every surface shares: the stateful coordinator, its at most 256 retry identities and the slot a Continue the owner certainly did not admit gives up (larry#846, ADR 0233); the pure types stay in `contracts::workspace`, simulated in `runtime::workspace::sim` |
|  | the TUI front and the serve host hold one coordinator per view generation over `executor::workspace_view`'s projection of the ledger's live rows, and the absent owner admits nothing (larry#484, ADR 0258) |
| `runtime::writers`, `runtime::retire` | Every journal writer and the run-state `advance`; `retire` picks the sealed runs a full run table, or a journal short of room, lets go, and it drops a tenant's run count and budget counter with its last tracked run (larry#489, larry#764, larry#864), simulated in `runtime::retire::sim_budget` |

## Invariants the module map carries

- Only `runtime::reconcile` completes a cancellation, and only with no owned effect open (ADR 0001).
- Only `runtime::writers` appends events, and every event folds the projection after it; commands enter by `Journal::accept_command`; `tick`, `runtime::reach` and `Runtime::admit` are the only syncs. `runtime::live` witnesses are private to `runtime`; `restore` rebuilds them from the journal.
