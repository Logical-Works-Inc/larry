---
type: ADR
title: "ADR 0260: The shipped package is consumer facing"
description: Why the installed package builds only `larry`, its help lists only user commands, and the repository's gates and eval harness are tests, not entry points.
resource: /docs/adr/0260-the-shipped-package-is-consumer-facing.md
tags: [larry, adr, entry-points, package]
generated: {by: opencode, at: 2026-12-08}
verified: none
reviewed: {by: opencode, method: codegraph caller search plus cargo nextest on lgwks-box; the release manifest test fails before the change}
status: proposed
stale_after: 2027-06-08
sources: [larry#903, Director 2026-12-02, ADR 0009, ADR 0101, ADR 0010, ADR 0014, ADR 0098]
---

# 0260: The shipped package is consumer facing

Status: proposed, 2026-12-08 (larry#903). Supersedes ADR 0009 and ADR 0101.

Node: N1
Decision: one installed binary, `larry`; the repository's gates and the eval harness are nextest tests, never commands.
Candidates: four binaries and eleven help words, gates as subcommands (6 programs installed); one binary with fifteen consumer words, gates as tests (1 program installed, `tests/release_manifest.rs`).
Reverses when: 1 product requirement needs an operator to run the matched evaluation set from the installed package.

## Context

The Director ordered on 2026-12-02: "U WILL REMOVE ALL ENTRYPOINTS THAT IS NOT CONSUMER FACING.
THERE WILL BE NO SEPARATE ENTRYPOINT FOR EVALS." The published crate `lgwks_larry` installed three
binaries besides `larry` (`larry-demo`, `larry-local-ci`, `larry-rerank`), and help listed five words
a person does not run: `eval`, `governance`, `tracker`, `mascot` and `mutants`. A user who installed
Larry had six programs and eleven commands where the product is one agent.

The frontier ships one user-facing command per product: `claude` (Claude Code), `codex` (OpenAI
Codex) and `cursor-agent` (Cursor) each install one executable, and their evaluation and CI tooling
is not a command an end user runs. Microsoft's Copilot and Copilot Studio likewise expose the
assistant, not the vendor's benchmark harness, to the user.

## Decision

- The package builds and installs one binary, `larry`. `src/main.rs`, `src/bin/larry-local-ci.rs`
  and `src/bin/larry-rerank.rs` leave, and the manifest declares no other binary.
- `larry help` lists only consumer commands: `help`, `mcp`, `acp`, `run`, `model`, `exec`,
  `verify`, `key`, `route`, `limits`, `floor`, `withdraw`, `task`, `code` and `serve`.
- The repository's own gates become `cargo nextest` tests in `tests/repository_gates.rs`: the
  governance check, the tracker render check, the mascot render check and the mutation verdict.
  `tests/release_manifest.rs` proves the installed binary set is `["larry"]`.
- `larry eval`, `src/eval*`, its journeys, `eval/*.json` and the executor origin code only it used
  (`execute_eval`, the evaluator repository authorization, the origin locks and sweep, the
  `SessionDoor::Eval` branch, `Fault::OriginKept`) are deleted. The route price parser it shared
  with `larry route price` stays in `executor::routes`.
- The mutation verdict keeps its data contract: `mutants::run` reads `REPO` and `RUN_ID` for the
  workflow, and `mutants::run_with` takes a `mutants::Source` so a test names the judged run and
  its `gh` without writing the process environment.

Rejected: keep the gates as hidden subcommands or feature-gated binaries. The Director ordered
every non-consumer entry point removed, and a hidden word is still an entry point. Rejected: keep
`larry eval` as a library-only benchmark. It is still a separate entry point for evals, which the
order forbids, and its origins needed executor paths outside the consumer door.

## Consequences

- `cargo install --path . --locked` installs `larry` alone; `larry help` names no repository tool.
- CI runs the gates as tests: `governance.yml` runs `tests/repository_gates.rs`, and
  `mutants-verdict.yml` runs `the_workflow_judges_the_downloaded_run` from main's checkout.
- The matched evaluation set and its scorecard are gone with ADR 0009 and ADR 0101. A future
  operator evaluation returns as a consumer feature with its own ADR, not as a second entry point.
- Reverses if the Director orders the evaluation harness shipped to users, or a product requirement
  needs an operator to run the matched set from the installed package; then that surface returns as
  a user command with its own ADR.
