---
type: ADR
title: "ADR 0258: every surface's Continue reaches the one coordinator in the runtime"
description: "ContinueCoordinator moves to runtime::workspace, the TUI's /work and serve's /t/{tenant}/workspace route project the ledger's live rows and continue through it, and the shipped owner is the absent-owner adapter."
resource: /docs/adr/0258-continue-reaches-the-coordinator.md
tags: [larry, adr, workspace, continue, tui, serve]
generated: {by: opencode, at: 2026-12-07}
verified: {by: opencode, method: both red tests failed on main and pass after, lgwks-box cargo nextest, 2026-12-07}
status: accepted
stale_after: 2027-06-07
sources: [larry#484, docs/invariants/03-runtime-2.md, docs/invariants/04-contracts.md, src/runtime/workspace.rs, src/executor/workspace_view.rs]
---

Status: accepted by the Director, 2026-12-08 (larry#484).
Approved-By: AskUserQuestion d47124da-eb64-4dab-8432-2ff044a424eb/toolu_019rybrW9Q4ESU5jwdKv4fQ2
Director answer: "Accept (Recommended)"

## Context

The Continue boundary (R20/R44/R51/R52/R64, D14/D25/D28) has no shipped caller:
`ContinueCoordinator`, `WorkBoard` and `MooWorkspaceAdapter` had test callers only,
and the stateful coordinator sat in larry-contracts, so the crate's no-state line
(docs/invariants/04-contracts.md) was false for it. PR #847 (ADR 0233) had freed a
slot a disconnected owner never admitted, but nothing reachable a person continued
to work through it. The issue's review left the route to the lead, and the lead
took wiring (Director 2026-11-26: massive completion of open issues, properly).

A surface needs a board with each run's revision, baseline and fence, and Larry
held none of those as facts. Wiring one anyway would have invented them.

## Decision

- The coordinator, its retry identities and its slot rule move to
  `runtime::workspace` (crate-internal); the contracts keep only the pure types:
  the board, the request, the receipt, the outcome, the owner trait and the
  absent-owner adapter.
- A surface's board is a projection of the runs Larry holds: the ledger's
  live task rows. Every field is read, never invented: the run and command ids are
  `identity::ids_of`'s (the ones the executor journals), the tenant is the
  authenticated one, the workspace is derived from the tenant like the worker id
  is (`larry/executor/workspace/v1`), the baseline digests the row's own content,
  the revision binds the projection generation, and the fence is zero because no
  Moo claim exists yet.
- `larry serve` answers `GET|POST /t/{tenant}/workspace`: the board, and a
  Continue validated, bounded and retained by the coordinator. One view
  generation per keyed tenant; a changed ledger read is a teardown, and durable
  identity across one belongs to the owner.
- The TUI's `/work` and `/work continue <n>` hold the same coordinator behind the
  same projection.
- The shipped owner boundary is `MissingMooAdapter`: every continue is answered
  `awaiting_dependency` or refused typed — never a fabricated queue. When Moo
  lands (Track 2), the surfaces swap the adapter and keep everything else.

## Rejected

- Waiting for the Moo owner: the issue stays red and the purity line stays false
  while the coordinator has no shipped caller; the lead took the wiring route.
- Inventing revision, baseline or workspace values: a board the owner cannot
  revalidate against is a grant Larry made up, the exact thing D14 forbids.
- Reusing `board_mut` for refreshes: a surface rebuilds its projection from the
  owner's read; a view that keeps rows its owner no longer holds lies.

## Consequences

A person can continue a running task from the TUI and over HTTP today, and the
answer is honest: nothing is admitted until a workspace owner is connected. The
retry identity the coordinator keeps lives inside one view generation, so a
changed board drops identities nothing could have been admitted under.

## Frontier

Microsoft's answer is Copilot's/Agent 365's continue-and-claim model: work items
resume against Graph/Planner records with an etag and a claim the service owns,
and a client that lost its session re-reads the record. Larry's slice binds the
same three facts (revision, baseline, fence) from its own records instead of a
service's etag, keeps the retry identity client-side until the owner admits, and
answers a disconnected owner with an explicit outcome rather than a cached
success. No numbers are claimed here; the workload comparison runs with Track 2.

## Strategic fit

Mission line: Logic OS replaces Microsoft's whole stack by 2027-03-21; this is
the operator agent's work-surface boundary (the plan's Track 2, "the operator
agent, the Copilot answer", with Moo as the claims owner). SHIP.md's #484 line
carries this PR and its measured numbers.

## Proof

- `tests/serve_journey/workspace.rs`
  (`a_workspace_continue_reaches_the_coordinator_over_http`) failed on main's
  source (`404, "no such route"`) and passes after.
- `runtime::workspace::sim::sim_refused_continues_then_one_valid_continue_succeeds`
  failed on main's source (`unresolved import crate::runtime::workspace`) and
  passes after (64 seeds).
- `test(~continue) or test(~workspace)`: 114 of 114 on toronto, 3.8 s.
- `cargo clippy --workspace --all-targets --locked -- -D warnings`: clean.

## Traceability

Closes #484. larry#846, ADR 0233; larry#211 (derived identities), ADR 0229;
larry#772 (the live-run rows), ADR 0221; D14/D25/D28; R20/R44/R51/R52/R64.
