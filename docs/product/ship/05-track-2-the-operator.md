---
type: Checklist
title: Larry ship checklist, Track 2: the operator agent, the Copilot answer
description: The Track 2: the operator agent, the Copilot answer lines of the ship checklist; each shipping PR ticks its own line.
resource: /docs/product/ship/05-track-2-the-operator.md
tags: [larry, plan, checklist, ship]
generated: {by: claude-code, at: 2026-12-02}
verified: none
reviewed: {by: claude-code, method: lines moved from docs/product/SHIP.md word for word, larry#871}
status: live
stale_after: 2026-12-16
sources: [/docs/product/SHIP.md, larry#871]
---
# Ship checklist: Track 2: the operator agent, the Copilot answer
## 4. Track 2: the operator agent, the Copilot answer (#70)
- [x] #88 `larry serve` on lgwks_bot::app, not Loco (ADR 0021): PR #167, 756 tests; cold 45.97 s, 225 crates; probe p99 0.221 ms. #727 (part of #504) one line and one count per refused bearer, route answer and reload, and a tenant reads its own counts (ADR 0189): PR #749, the metrics route answered 404 before, 116 of 116 serve,
  - checklist and ADR tests pass on oracle, keyed probe p50 275 us before and 301 us after, p99 4.18 ms and 3.58 ms (old and new alternated, loaded box). #504 every answer the app edge writes is counted by route and status and timed, and a tenant reads its own counts (ADR 0231): PR #845, the host printed no line for a 404 on main's source,
  - 259 of 259 serve, governance, ADR, checklist and register tests pass on toronto; under 10,000 requests a column, 0 errors, 8 alternated runs a side on toronto at load 7 to 15, p99 on kept connections 19.5 ms before and 13.0 ms after and with a handshake each 68.8 ms and 92.4 ms, both inside the run spread, host peak RSS 21,180 and 21,430 kB,
  - no crate added. #505 `larry serve` ends TLS itself with a certificate and key, and without them stays loopback only (ADR 0192): PR #762, the curl journey on `0.0.0.0` failed before, 10,000 probes with a full handshake each p50 39.5 ms, p99 81.3 ms, on kept connections p99 10.8 ms, 0 errors, host peak RSS 16,516 kB on oracle, 174 crates unchanged.
- [ ] #89 tenant keys and human sign-in. Proof: two identities on one run id at once. Service keys: #168, PR #169.
- [ ] #90 runtime API over the durable journal. Proof: two tenants under kill -9 of `larry serve`. #835 (part 1 of #90) a tenant submits a task with `POST /t/{tenant}/tasks` (ADR 0228): PR #844, the four submit journeys failed before, 102 of 102 serve tests pass on oracle, 10,000 submits with 0 errors, p99 104.9 ms at box load 3.5. #836 (part 2 of #90)
  - a tenant lists and reads its kept sealed reports with `GET /t/{tenant}/receipts` and `POST /t/{tenant}/receipts/read` (ADR 0237): PR #852, the receipt journey failed before, 203 of 203 serve, report, checklist, ADR and help tests pass on oracle with main's answer observer (ADR 0231), 10,000 asks with 0 errors, p50 14.2 ms, p99 46.9 ms,
  - peak RSS 37,856 KiB. #837 (part 3 of #90) a tenant cancels its running task with `POST /t/{tenant}/tasks/cancel` through the one withdraw fence (ADR 0262): PR #940, the cancel journey failed before,
  - 3192 of 3192 tests pass on toronto, 24 cancels p50 0.85 ms, p95 6.07 ms, p99 11.26 ms, serve peak RSS 19,848 KiB.
- [x] #903 one consumer entry point: the installed package builds only `larry`, its help lists only user commands, the repository gates run as nextest tests, and `larry eval` and its origins leave (ADR 0260): PR #941, the installed binary set is only `larry` on lgwks-box, every gate and mutation test passes.
- [ ] #91 out-of-band approval mail. Proof: an impersonated approval is refused with a typed error.
- [ ] #115 phone surface over the runtime API (after #90). Proof: a replayed approval is refused.
- [ ] #92 load test and Copilot Studio journey. Proof: 10,000 req/s on 1 to 2 vCPU with p50/p95/p99, error rate and peak RSS; the approval count a user sees against Copilot Studio.
- Acceptance cases for this track, not PRs: #27 to #46 (errands and threats), #54, #55, #58, #59.
