---
type: Instructions
title: Larry repository execution contract
description: Working rules for humans and agents in Larry, reconciled with the estate rulings to 2026-11-03.
resource: /AGENTS.md
tags: [governance, agents, larry]
generated: {by: claude-code, at: 2026-12-15}
verified: none
status: active
stale_after: 2027-01-15
sources: [Director orders 2026-09-15 to 2026-11-03, /GOVERNANCE.md, /specification.md, /docs/product/README.md]
---

# Larry execution contract

A newer Director order beats every older line, including lines in this repository. Read this file,
GOVERNANCE.md, INVARIANTS.md and the plan before the first edit.

## What Larry is

- Larry (`Logical-Works-Inc/larry`, public alpha, formerly Rocco) is an always-on agent harness: an agent that
  works for a person, asks before it acts and can account for every effect.
- Rocco is a separate embedded harness; nothing here is Rocco, and every crate and document says Larry (larry#131).
- The plan is [the product plan](/docs/product/README.md); the next PR is the first open line of its
  [ship checklist](/docs/product/SHIP.md). specification.md owns every requirement, decision, falsifier,
  cell and axis ID; INVARIANTS.md holds the runtime rules; LICENSE is HL3-FULL plus Part B, not open source.

## One owner per capability

- Logicalworks-Crates is the root of every dependency chain. `lgwks_runtime` owns the durable journal, the ECS
  world and the app SDK (`lgwks_runtime::app`); Larry's own journal and fold move onto it (plan, Track 1).
- Secure-Authority owns capabilities and authority; Logical-DB owns state, sync and the memory store;
  Nova owns sandboxed code execution; Moo owns workspace claims and the revenue-slice journey (moo#184);
  Sentinel keeps its owner; Drishti owns the UI stack; logical_ci owns verdicts.
- Memory implementation waits for Logical-DB readiness: no substitute store, no pretend adapter.
- MatrAIx is one evaluation source; never modify it or pass simulated satisfaction off as human results.

## Finding and deciding

- Locate code with `codegraph`, recall estate memory with `wwfd query`, read with the Read tool.
- Before an owned edit: `design-gate.mjs research` then `design-gate.mjs plan` from the repository root.
- The `rerank` module (`--features rerank`, ADR 0013) ranks with the pinned local Qwen3 when wanted, and
  the governance test checks that every receipt is well formed.

## Dependencies

- `lgwks_*` crates are exact-pinned to the newest release (rust-guard ESTATE-LATEST).
- Any reproducible, advisory-free OSS crate is allowed when its manifest line cites an open `gap` issue on
  `Logical-Works-Inc/logicalworks-crates` and the gates stay under 5 minutes (rust-guard GAP). Its row in
  `contract/APPROVED.toml` names that issue. Loco.rs fills web, ORM, jobs, mail and auth gaps; the
  owner of every capability is set in `docs/dependencies/cargo-sweep.md`, and a new edge updates it.
- New workspace members or crates of ours need the Director's name.
- A broken upstream edge gets a pin plus an issue.

## Gates

Run from the repository root, one cargo suite on the machine at a time, each under 5 minutes:

```sh
cargo build --bins --locked
cargo nextest run --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
lgwks-deps check .   # cargo install lgwks_deps --version 9.0.0 --locked --bin lgwks-deps; tests/deps_register.rs audits too
git diff --check
```
The document, tracker, mascot and mutation verdict checks are `cargo nextest` tests (`tests/repository_gates.rs`)
the suite above runs, never subcommands a user types (Director 2026-12-02, larry#903; ADR 0260). The checker,
PTY journeys and reranker are Rust (ADR 0010, 0011, 0013, 0014), so CI runs no Python. Agents may not run Python
locally. CI runs on `ubuntu-latest`, `macos-latest` and `windows-latest`, never self-hosted (larry#116). Launch Larry with
`cargo run --locked --bin larry`; fixture runs are not backend, device or fleet acceptance.

## Size law

A `.md` file holds at most 120 lines, and the governance test refuses one past it; a code file at most 750
code lines and 1000 in all. specification.md, log.md, research-ledger.md and CODEBOOK.md are indexes over
parts in `docs/<name>/`, read as one document (larry#155, ADR 0015): a new entry goes into the last part (a
codebook row into its organ's part, ADR 0205), and log.md inventory lines move only when specification.md moves.

## Self-maintenance

1. Classify a new direction: requirement, settled decision, correction or evidence.
2. Put it in its one home: an ID in specification.md, a rule in INVARIANTS.md, an order in the plan, a
   working rule here and in GOVERNANCE.md, a task in an issue. Never create a competing instruction file.
3. Preserve stable IDs and earlier acceptance obligations; supersession names the Director's order.
4. The shipping PR ticks its ship-checklist line; tracker data moves with a cell or falsifier (CI checks it).
5. Each change carries a traceability line: IDs addressed, what is proven, what is NOT RUN or ESTIMATE.

## Tests and evidence

- At least half the tests are seeded deterministic simulations (`sim_*`): one seed drives time, I/O and
  randomness; same seed, same trace hash. No sleeps, no unseeded randomness, no `#[ignore]`.
- Each new API gets an adversarial or negative case. Tests drive the shipped binary through its public
  interface under kill -9, slow owners and full disk, and report p50/p95/p99 and peak RSS.
- Label claims READ, DOC, TARGET, ESTIMATE, MEASURED, UNKNOWN or NOT RUN. A diagram, checker pass, review
  or receipt is not runtime proof.
- Workspace lints forbid `unsafe_code` and the panic family; never lower a lint to clear a failure.

## Delivery

- One task, one issue, one branch, one PR. Planned work is filed as issues sized to one PR, as sub-issues of
  the order they serve; the PR body says `Closes #N` (a keyword only in a commit does not link the PR, and a
  "close #N" left in a branch commit links that issue too: write issue lists without closing verbs). Commit
  only on `rust-guard: GO COMMIT` with a design-gate plan trailer.
- `main` has no branch protection (read 2026-11-03), so the endpoint is a merged PR on a green CI run, then
  local and remote in sync. Merge each falsifier PR as it goes green; stacked PRs left open conflict.
- Subagents only on the Director's explicit order; a subagent never merges its own PR.
- Another running session on this repo is a peer: message it and agree the order; never overwrite its work.

Prohibited: claiming done without the gate output; reaching into other repositories without an order;
weakening lints, gates or pins to make a failure disappear; installing host hooks or daemons from here;
publishing anything from this repository without the Director naming it.

## Engineering standard
Build for the user, who never sees the complexity: a simple, fast surface over a core that survives crashes, load,
hostile input and other tenants. Each change answers its user's questions: is it better than what I use, is it
instant, can I reach it, does it work for me and on my device, does my work survive a crash and a rush, is my data
mine alone, is it safe, will it act the same tomorrow, will you know when it breaks, is it what it says, can it be
changed and replaced safely, does it cost only what I asked for. Past fixes and one-user notes are defects, never
the design: read them for the class, then build for every user.
