---
type: Checklist
title: Larry ship checklist, Track 0: estate alignment
description: The Track 0: estate alignment lines of the ship checklist; each shipping PR ticks its own line.
resource: /docs/product/ship/03-track-0-estate-alignment.md
tags: [larry, plan, checklist, ship]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: `larry governance` printed `PASS: document structure and governance inventory` and `cargo nextest run -E 'test(/governance|ship|toolchain|readme/)'` passed 209 of 209, 2026-12-15}
status: live
stale_after: 2026-12-16
sources: [/docs/product/SHIP.md, larry#871]
---
# Ship checklist: Track 0: estate alignment
## 2. Track 0: estate alignment (parallel with section 1)
- [x] #131 rename Rocco to Larry (Director 2026-11-06). Proof: the Gates green under the new names; 582 tests in 10.3 s under `larry-demo`, `larry-contracts` and `larry-runtime` (ADR 0005).
- [x] #53 the nine Python tools in Rust: steps 1 #145, 2 #147, 3 #150, 4 #152, 5 #154 (nextest), 6 #155 (split). Proof: no tracked `.py`, no Python step in CI or `cargo local-ci`, every `.md` at most 120 lines (`larry governance`). #763 CODEBOOK.md is an index over one part per organ, so a module row edits only its part (ADR 0205): PR #773,
  - 81 of 81 rows and 6 of 6 bullets moved unchanged, CODEBOOK.md 120 lines before and 33 after, 194 of 194 governance, codebook, ADR and checklist tests pass on toronto.
- [x] #103 `issue-link` fails a PR closing no issue. Proof (#149): run 42364512157 red without `Closes`, 42364569033 green.
- [x] #133 dependency register on lgwks-deps schema 3: PR #135, `lgwks-deps check .` prints OK (was REFUSED). #766 the suite audits the register with the checker's library and each edge records its measured exit (ADR 0197): PR #767, 7 refused lines to the 2 `OR` misreads of logicalworks-crates#1181, the test failed on 6 of them before.
- [x] #170 hardening: clipboard-win off yanked 5.4.1, 34 locked to newest, appcui_proc_macro held (crates#841): PR #171.
- [x] #178 every document current, the Rocco rename finished: PR #179. #180 lgwks_bot 8.2.0, lgwks_deps 6.3.0: PR #185, 800 tests. #187 lgwks_bot 8.3.0: PR #188, 824 tests. #189 lgwks_std 4.1.2, lgwks_bot 8.3.1, lgwks_deps 7.2.0: PR #190, 824 tests. #191 lgwks_std 4.2.0, lgwks_bot 8.4.0: 824 tests. lgwks_std 4.2.1, lgwks_bot 9.0.0, lgwks_deps 7.3.0,
  - lgwks_ast 6.1.0 (rust-guard ESTATE-LATEST): PR #342. #393 lgwks_std 5.0.0, lgwks_bot 10.0.1, lgwks_ast 6.1.1, lgwks_deps 8.0.0: 228 to 213 crates. #396 lgwks_bot 10.0.2 (no public item changed): 1292 tests. #433 every lgwks_runtime item named through `kernel`, the Loco boundary measured on 1.3.1 (ADR 0104); lgwks_bot 10.0.3;
  - #434 a model transport failure keeps its stage and kind, the durable replace syncs its directory: PR #437. #671 lgwks_std 5.1.0, ureq 3.5.2 (rust-guard ESTATE-LATEST), beside the #671 fix below. Part of #504, lgwks_bot 10.1.0 (`App::observe`, crates#1177; rust-guard ESTATE-LATEST): the lock moves lgwks_bot alone, no source change.
- [x] #909 lgwks_deps 9.0.0 (rusqlite's statement cache; gpui left the storefront, crates ADR 0097): the retired-run store parses each statement once per connection, PR #911. The three 100,000-run sims on oracle 12.3, 14.8, 15.2 s to 7.6, 10.1, 10.1 s. lgwks_deps 8.0.0 stays locked for the published lgwks_bot 10.1.0. lgwks_deps 9.1.1, its newest release, with larry#861.
- [x] #932 (part of #930) lgwks_std 6.0.0, lgwks_bot 11.0.0, lgwks_ast 6.1.2, lgwks_deps 9.2.0, lgwks_macros 2.1.5 (rust-guard ESTATE-LATEST): one lgwks_deps left in the lock, no bevy crate; lgwks_std 6 dials direct unless asked, so an unjudged model call asks for the environment proxy (crates#1169): PR #931, 3175 of 3175 tests on toronto.
- [x] #930 (second half) `larry serve` ends TLS on the estate edge through `App::serve_tls` and `Tls::from_pem`, and the direct `rustls` edge leaves with its register row and sweep line (ADR 0264, supersedes ADR 0192): PR #934,
  - the new structural test failed on the old features list, 11 of 11 focused tests on oracle, the seven #505 TLS and non-loopback journeys pass, 10,000 TLS probes at p50 0.78 ms kept alive and 17,060 kB peak RSS.
- [x] #942 lgwks_std 6.1.0, lgwks_bot 11.0.1, lgwks_ast 6.2.0, lgwks_deps 9.3.0, lgwks_macros 2.2.0 (rust-guard ESTATE-LATEST): no source change; lgwks_deps 9.3.0 reads an SPDX `OR` (crates#1181), so the register audit exempts no licence finding: PR #943.
- [x] #177 gap: pin the ci.yml `rust` job's three actions to commit SHAs (Director 2026-11-09: not yet): fixed by #314, ee70f83; no workflow uses a mutable tag (read 2026-11-23).
- [x] #960 lgwks_std 8.1.0, lgwks_bot 13.1.0, lgwks_ast 6.3.2, lgwks_deps 9.4.0, lgwks_macros 2.2.2 and Rust 1.100.1 (rust-guard ESTATE-LATEST, RUST-LATEST): run ids come from one process `V7Generator`; the lint floor adds four lints, and the journal's lost-ack seam moves into its backing (#966).
- [x] #1036 lgwks_std 8.1.0, lgwks_runtime 0.1.0, lgwks_ast 7.0.0, lgwks_deps 9.4.0, lgwks_macros 3.0.0 (rust-guard ESTATE-LATEST): lgwks_bot is renamed lgwks_runtime (crates ADR 0052); the sanctioned rename moves every source, test, doc and register row: PR #M.
- [x] #1079 lgwks_std 8.2.0, lgwks_runtime 0.2.0: no source change, and no behaviour Larry uses changes, `larry serve` included: PR #1080.
- [x] #1087 lgwks_std 8.3.0, lgwks_runtime 0.3.0: `larry serve` answers 415, 405, 400 and `HEAD` as the estate edge does: PR #1088.
- [x] #1097 Rust 1.101.0, lgwks_runtime 0.3.1, wasmi 2.0.6, rustix 1.1.7 and the newest compatible lock, but for three: `parking_lot` 0.12.5, the version crossterm takes, and `rustls` 0.23.47 and `ureq` 3.5.2, the last releases before each turns from `ring` to `aws-lc-rs`: PR #1098.
