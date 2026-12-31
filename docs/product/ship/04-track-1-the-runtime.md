---
type: Checklist
title: Larry ship checklist, Track 1: the runtime on lgwks_runtime
description: The Track 1: the runtime on lgwks_runtime lines of the ship checklist; each shipping PR ticks its own line.
resource: /docs/product/ship/04-track-1-the-runtime.md
tags: [larry, plan, checklist, ship]
generated: {by: claude-code, at: 2026-12-02}
verified: none
reviewed: {by: claude-code, method: lines moved from docs/product/SHIP.md word for word, larry#871}
status: live
stale_after: 2026-12-16
sources: [/docs/product/SHIP.md, larry#871]
---
# Ship checklist: Track 1: the runtime on lgwks_runtime
## 3. Track 1: the runtime on lgwks_runtime (#68, one row per PR)
- [x] #74 clock: PR #159, determinism green both sides; replay p50 58.1/62.5 us, p99 154.3/108.9 us (256 seeds). #580 a past expiry is authorized only while its lag is under the skew bound (ADR 0137): PR #584, 644 contracts and runtime tests on toronto.
- [x] #75 journal on RecordJournal, group-committed, a dead task recovered unrerun (ADR 0023): PR #172, 775 tests; `larry exec` p50 70.0/78.1 ms, p99 96.3/98.3 ms (32 runs, debug), peak RSS 12.5/13.2 MiB. #487 every journal record is tagged under a host key the state directory does not hold, and a journal from before the key is recovered once (ADR 0193):
  - PR #760, a journal that `main`'s binary left under kill -9 was recovered by the new binary and the same bytes put back were refused, `larry exec` p50 57 ms before and 58 ms after, p99 104 and 101 ms (40 alternated runs each, oracle, dev profile). #486 a restore refuses a forged from-state, outcome, receipt, command fact,
  - question or answer before applying it (ADR 0199): PR #776, 24 forgery classes over 2,048 seeds all refused, restore of 240,000 entries 2.90 s before and 3.12 s after (toronto, test profile). #493 a record holds its payload as it is, not as a JSON number array (ADR 0234): PR #851,
  - 1,000 records of 16,384 B went from 59,749 to 16,625 B each and their restore from 836 ms to 134 ms on oracle, and the older shape is still read.
- [x] #76 fence on broker (ADR 0024): PR #173, 780 tests; `larry exec` p50 75.1/75.4 ms, p99 79.8/80.9 ms, 13.2/13.1 MiB. #612 the reach handoff and its offline count are private methods, so a seeded sim withdraws authority between the mint and the handoff (ADR 0153): PR #629, 94 of 94 changed-binary tests on oracle; lines covered on toronto,
  - before to after: `rerank.rs` 270/320 to 308/320 (96.3%), `reach.rs` 67/84 to 97/102 (95.1%), `payload.rs` 63/75 to 72/72, `eval_cli.rs` 13/17 to 17/17, `legacy.rs` 39/44 to 44/44 (2224 of 2225 passed, the one failure is #639). #664 a closed fence answers `Closed` to a repeat past-the-end report,
  - and `fence::sim_broker` sims the paths only the module reaches: PR #720, `fence.rs` lines covered on toronto 198/212 to 208/215 (96.7%).
- [x] #77 gate on GrantSet and cap::Auth: PR #163, 729 tests; replay p50 49.9/49.7 us, p99 94.5/86.8 us (ADR 0018). #478 a decoded grant, command, event, receipt or binding is one its constructor would build (ADR 0177): PR #718, a grant at depth 4 decoded before and is refused after,
  - 797 of 797 contracts and runtime tests pass on toronto. #481 an effect payload is bound by the digest its owner streams, up to 256 MiB (ADR 0190): PR #750, a 63,000-byte instruction was refused by the shipped `larry acp` before and runs after, 998 of 998 executor and journey tests pass on oracle, 10 MiB binds p50 17.5 ms, p99 52.1 ms,
  - peak RSS 13,264 KiB. #479 every digest frames its parts under its kind's domain and an older digest is still checked the old way (ADR 0187): PR #746, two splits of one text gave one digest before, 865 of 865 contracts, runtime, ADR and checklist tests pass on oracle after,
  - a 256-byte content digest p50 541 ns to 597 ns. #483 an effect intent is written only by its constructor (ADR 0218): PR #798, a holder wrote another tenant into a built intent before and that write does not compile after, 462 of 462 focused tests pass on oracle, CI mutants caught 24 of 24 viable on each of x86_64 and aarch64. #846 (part 1 of #484)
  - a Continue the owner never admitted gives up its slot (ADR 0233): PR #847, the new sim failed on main's source at command 256, 122 of 122 contracts tests pass on oracle. #484 (part 2) every surface's Continue reaches the one coordinator in the runtime, the TUI and serve answer it over the ledger's live rows (ADR 0258): PR #928,
  - the serve journey and the 257-refused sim failed on main's source, 114 of 114 `test(~continue) or test(~workspace)` on toronto in 3.8 s.
- [x] #78 retry on lgwks_bot::retry, ahead of #75 to #77 (Director 2026-11-08): PR #160, 725 tests; replay p50 62.8/49.9 us, p99 125.4/94.5 us (256 seeds); a retry past the authority lease is refused (ADR 0017).
- [x] #79 projection on the runtime crate's record view, `lgwks_runtime::ecs::RecordProjection`, and a fact is judged before the journal takes it: PR #1101, 2,709 tests on toronto, `sim_replay` and `sim_multitenant` among them; on oracle (release, before to after) a tick with 10,000 cancelling runs p50 1,518 to 1,387 us,
  - a receipt at 60,000 runs p50 64 to 82 us, a restore of 240,000 entries 1.11 to 1.03 s and of 180,000 with receipts 1.40 to 1.47 s, peak RSS 540,684 to 540,880 KiB.
- [ ] #80 tick and consumer on app scope and tenant_store. Proof: `sim_lifecycle`, `sim_consumer`, `sim_cancel`.
- [x] #68 step 4 (#164): every executor task passes the runtime gate, `LARRY_POLICY` (ADR 0019): PR #165, 734 tests; `larry exec` p50 63.6/62.6 ms, p99 111.7/66.1 ms (64 runs, debug), peak RSS 10.9/11.8 MiB. #477 the grant is judged at the effect boundary with its holder and typed cost, before every mutating reach (ADR 0171): PR #691,
  - 4 boundary sims failed on the code before, 792 of 792 runtime and contract tests pass on oracle, an intent record grows from 1,452 to 1,762 bytes. #476 an effect with no scope is refused and an unmapped deficit denies (ADR 0175): PR #702, the scope-less and deficit tests failed on the code before, 802 of 802 runtime and contract tests pass on oracle.
- [x] #101 E47 protocol negotiation before ingress, the executor its caller (ADR 0020): PR #166, 742 tests. #485 `Runtime::submit` and its unjournaled queue are gone, so the payload ceiling and the tenant share bind every caller (ADR 0184): PR #722, both sims failed on the code before (an oversized command was authorized,
  - tenant B was refused behind tenant A), submit and tick at 60,000 runs p50 582 us before and 571 us after, p99 4.8 ms and 3.5 ms. #491 a full pending set answers a retry or a reuse of a used identity and refuses only new commands (ADR 0226): PR #832, the new sim got `Overloaded` for a held command's retry at seed 0 before, 256 seeds answered after,
  - submit p50 at 60,000 runs 99.9 us before and 94.8 us after, p99 404 us and 164 us, peak RSS 535,000 KiB both (oracle, 64 samples).
- [x] #100 E28 durable admission before the acknowledgement, corrections at a safe boundary (ADR 0025): PR #174, 785 tests.
- [x] #99 E71 a restart recharges no offline authority, old settings revive nothing (ADR 0026): PR #175, 790 tests.
- [x] #98 E30 durable scoped questions, expiry never consent (ADR 0027), PR #25 ported: PR #176, 797 tests. #867 a question expires within `question_horizon` (ADR 0245): the e30 case failed before (a century-long question was admitted).
- [x] #182 defects 2 and 7: a restart spends the dispatch budget the journal recorded, and nothing in memory moves before the sync (ADR 0017, ADR 0036): PR #199, 831 tests.
- [x] #182 defect 3: a run id never repeats across processes, and a client retry that names its idempotency key runs once (ADR 0037). Proof: the keyed retry runs its command once and both receipts verify; a killed run's keyed retry answers from its recovered journal and runs nothing; 858 tests.
  - PR #218. #834 a keyed run keeps its report before its journal goes, so a store that refuses it runs nothing twice (ADR 0227): PR #840, both new journeys failed on main's source,
  - 150 of 150 focused executor tests pass on oracle. #497 a keyed run id declares UUID version 8 and a key filed by an earlier build keeps its id while its record stands (ADR 0229): PR #848, the version journey failed on main's source, 102 of 102 identity, recovery, idempotency and ship list tests pass on oracle with main merged,
  - keyed retry p50 9.3 ms without the second lookup and 10.3 to 11.3 ms with it (32 runs each, oracle at load 9 to 18). #866 the recovery window takes the journals tried fewest times first, counted in the ledger (ADR 0247): the window sim failed on main (1,025 kept journals starved a fresh one), passes in 0.96 s on oracle with 271 of 271 recovery,
  - ledger and executor tests.
