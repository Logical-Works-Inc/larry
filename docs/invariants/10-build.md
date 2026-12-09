---
type: Invariants
title: Larry invariants, Build
description: The Build rules of INVARIANTS.md, one rule per line.
resource: /docs/invariants/10-build.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: rules moved from INVARIANTS.md word for word, larry#871}
status: public-alpha
stale_after: 2026-12-16
sources: [/INVARIANTS.md, larry#871]
---

# Larry invariants: Build

- The suite-safe dev profile keeps Larry workspace packages at opt-level 1 and dependencies at opt-level 2, with Cargo's default for build scripts and proc macros; selective overrides are refused because the hosted suite is the per-PR cost. Test: `tests/cold_build_profile.rs` (`dev_profile_optimizes_workspace_hot_path_only`) and the hosted `test` job.
- `cargo local-ci` writes its receipt under `--receipts`, else `LARRY_STATE_DIR`, else `CARGO_TARGET_DIR/local-ci`, each made absolute against the caller's directory, else the checkout root's `target/local-ci`; it resolves that before git or any lane runs, and an empty or non-UTF-8 value, or a `--receipts` without one directory,
  - exits 1 naming its source and writes nothing. Why: a fixed `$HOME/wwfd/state` held receipts from separate worktrees, and a bad value reported after every lane ran wastes the run (larry#440, ADR 0123). Test: `tests/local_ci_journey.rs` (`a_non_unicode_state_dir_exits_one_naming_the_variable`, `an_empty_receipt_directory_exits_one_naming_its_source`,
  - `a_receipts_flag_without_one_directory_exits_one_with_the_usage`), `larry-local-ci` `tests` (`a_state_dir_receipt_is_written_under_the_requested_directory`, `a_receipts_flag_wins_over_the_state_environment`, `a_relative_receipt_directory_is_absolute_against_the_callers_directory`, `the_default_receipt_directory_is_left_to_the_checkout_root`).
  - Every lane runs in order every time; any red lane, a git that cannot name the root, branch or head, a log or receipt that cannot be written, or a head that moved between the first lane and the last (ADR 0138) exits 1, and an earlier receipt stays whole; test `tests/local_ci_journey.rs` (`sim_every_set_of_red_lanes_runs_every_lane_and_writes_no_receipt`,
  - `sim_a_head_that_moves_while_a_lane_runs_writes_no_receipt`, `a_head_unknown_before_the_lanes_writes_no_receipt`, `sim_a_kill_in_any_lane_keeps_the_earlier_receipt`, `a_log_closed_mid_run_starts_no_further_lane`, `eight_checkouts_sharing_a_receipt_directory_leave_one_whole_receipt`).
- CI builds the suite once and runs it once: every integration test is a module of the one `it` binary, and `simulation` and `e2e/journey` read the
  - `test` run's JUnit report with `larry junit check`, ending red when it is missing, cut or not green. A row skips only on a lookup-only record of its own
  - inputs that a passing push to main saved (ADR 0265, larry#945). Test: `tests/it_root.rs`, `tests/junit_journey.rs`, `tests/ci_fallback_job.rs`
  - (`a_job_skips_only_on_a_record_of_its_own_inputs`, `only_a_passing_push_to_main_writes_a_record`, `the_report_checks_read_the_one_run_and_fail_closed`).
- The mutation lane builds a shard once: only the `Run this shard` step compiles incrementally, so a mutant rebuilds what it touches, and a shard holds ten mutants (ADR 0266, larry#944).
  - Why: with incremental off, every pair of mutants paid a full package build, 202 s each against 443 s of tests in all. Test: `tests/ci_fallback_job.rs` (`the_mutants_lane_caps_its_shards_and_bounds_each_one`).
