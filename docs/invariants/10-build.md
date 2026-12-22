---
type: Invariants
title: Larry invariants, Build
description: The Build rules of INVARIANTS.md, one rule per line.
resource: /docs/invariants/10-build.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-02}
verified: none
reviewed: {by: claude-code, method: rules moved from INVARIANTS.md word for word, larry#871}
status: public-alpha
stale_after: 2026-12-16
sources: [/INVARIANTS.md, larry#871]
---

# Larry invariants: Build

- The suite-safe dev profile keeps Larry workspace packages at opt-level 1 and dependencies at opt-level 2, with Cargo's default for build scripts and proc macros; selective overrides are refused because the hosted suite is the per-PR cost. Test: `tests/cold_build_profile.rs` (`dev_profile_optimizes_workspace_hot_path_only`) and the hosted `test` job.
- The repository's gates are `cargo nextest` tests, never a second binary or a local-CI harness (Director 2026-12-02, larry#903): `tests/repository_gates.rs` runs the governance, tracker, mascot and mutation-verdict checks, and CI calls those tests.
  - Why: a tool binary in the published package is an entry point a consumer can run, and the Director removed every one that is not consumer facing (ADR 0260). Test: `tests/release_manifest.rs` (`the_installed_binary_set_is_only_larry`).
- Every `tests/*.rs` is a module of the one `it` test binary, and `repository_gates` is the only other test target; CI runs the suite in `test` alone, each target on exactly one of its two runners (larry#945, larry#1059).
  - Why: 122 targets linked one by one cost 4 min a hosted run, and one runner for all took 373 s. Test: `tests/it_root.rs` (`every_test_file_is_compiled_into_the_one_binary`, `the_manifest_builds_exactly_the_two_test_targets`, `the_two_runners_run_every_target_exactly_once`), `tests/ci_fallback_job.rs`.
