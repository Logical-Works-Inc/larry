---
type: Invariants
title: Larry invariants, Workspace and dependencies, part 1 of 3
description: The Workspace and dependencies rules of INVARIANTS.md, part 1 of 3, one rule per line.
resource: /docs/invariants/05-workspace-1.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-02}
verified: none
reviewed: {by: opencode, method: removed the blank line git diff --check refused}
status: public-alpha
stale_after: 2026-12-16
sources: [/INVARIANTS.md, larry#871]
---

# Larry invariants: Workspace and dependencies, part 1 of 3

- One workspace, one lockfile, one lint set; no second repository. Why: the split runtime repo drifted and was deleted (2026-10-26). Test: `cargo metadata --locked`.
- One compiler: `rust-toolchain.toml` pins Rust 1.100.0 (rustfmt, clippy), the workspace `rust-version` is 1.100, and every `dtolnay/rust-toolchain` step of ci.yml, governance.yml and mutants.yml installs 1.100.0, never `stable`.
  - Why: the Mac built with 1.100.0, Oracle with its default 1.98.0 and the hosted runners with whatever `stable` was that day, and the x86_64 box holds only 1.100.0 (Director 2026-11-23, larry#406, ADR 0097). Test: `tests/ci_fallback_job.rs` (`the_toolchain_is_the_mandated_rust`).
- The mutation verdict is `mutants-verdict.yml` on `workflow_run`: main's checkout runs the `the_workflow_judges_the_downloaded_run` test, which reads main's floor and caps and the judged run's artifacts and latest jobs as data through the governance bounded reader, refuses an unknown artifact, an extra or linked file, a malformed or 4 MiB+ file,
  - a failed or missing plan or shard job and outcomes that are not one per planned mutant, fails under the floor, judged apart or with an architecture that has planned mutants and none viable (`no viable mutant: unviable N, timeout M`);
  - it posts `mutants / verdict` on the head commit; `mutants.yml` holds no verdict and nothing runs `pull_request_target`. The verdict is a `cargo nextest` test, never a subcommand (larry#903, ADR 0260).
  - Why: GitHub runs a pull request's own workflow file, so its verdict could be edited to `exit 0` (larry#387, ADR 0098), and a score over zero viable mutants passed with nothing proved (larry#519). Test: `tests/mutants_verdict_journey.rs` (`score_fails_when_an_arch_has_no_viable_mutant`, `sim_a_pass_implies_a_viable_mutant_caught_at_the_floor`,
  - `sim_every_generated_run_gets_the_reference_verdict`, `the_verdict_runs_from_the_default_branch_and_runs_nothing_of_the_pull_request`, `no_mutants_pass_and_a_wrong_command_line_is_refused`, `the_mutants_verdict_refuses_the_edges_of_a_name_and_a_setting`), `tests/mutants_hostile_journey.rs`, `tests/mutants_paged_journey.rs`, `tests/repository_gates.rs`.
- Every lgwks_* pin is the newest release, and the documents name the locked ones. Why: estate rule ESTATE-LATEST (2026-11-03), and a doc naming an old pin is drift (larry#178, #180). Test: rust-guard ESTATE-LATEST at Edit and pre-commit, `governance::tests::governance_names_the_locked_lgwks_deps`, `governance::tests::the_cargo_sweep_names_every_locked_estate_release`.
- A third-party crate cites an open `gap` issue on Logical-Works-Inc/logicalworks-crates on its manifest line, and the suite audits `contract/APPROVED.toml` with the checker's own library (`lgwks_deps::check_dependencies`): an edge with no approval, an unapproved kind, a licence the register no longer matches or a missing or invalid retire table fails it,
  - the only excepted findings are the two `OR` misreads of logicalworks-crates#1181, and an expired review date is the command's verdict alone. Why: every dependency is later replaced by the estate, and the checker ran by hand while main drifted into 7 refusals (larry#766, ADR 0197).
  - Test: rust-guard GAP, `tests/deps_register.rs` (`the_dependency_register_admits_every_edge`).
- One SQLite engine per binary: `lgwks_deps/sqlite` (the executor ledger, ADR 0004); Loco's `db-sqlite`, if it lands, links the same `libsqlite3-sys` (0.40 under `lgwks_deps` 8.0.0 and `loco-rs` 1.3.1, measured 2026-11-24, ADR 0104), and a Loco or rusqlite bump that splits them is refused, never resolved by a second engine.
  - Why: two crates that declare `links = "sqlite3"` cannot share one graph, which kept Loco's SQLite off from 2026-11-03 to 2026-11-24 (logicalworks-crates#849). Test: `cargo tree --locked -i libsqlite3-sys` names one version, and `cargo metadata --locked` refuses to resolve two.
