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
- Every `tests/*.rs` is a module of the one `it` test binary, and `repository_gates` is the only other test target; on Linux CI runs the suite in `test` alone, each target on exactly one of its two runners (larry#945, larry#1059).
  - Why: 122 targets linked one by one cost 4 min a hosted run, and one runner for all took 373 s. Test: `tests/it_root.rs` (`every_test_file_is_compiled_into_the_one_binary`, `the_manifest_builds_exactly_the_two_test_targets`, `the_two_runners_run_every_target_exactly_once`), `tests/ci_fallback_job.rs`.
- Windows is a target that starts nothing yet: the library and the binary build there, and each task, session, clone, MCP server, export and model call is refused typed. A target that is neither Unix nor Windows does not build. Exec opens the ledger as it loads its settings, so it is refused there, before the clone, a command or the model.
  - Nothing opens it: `LARRY_EXEC_OPEN=1` is `ExecError::OpenRefused` before a store is opened, `prepare_task` refuses whatever the settings say, no file or cgroup proves a container, `executor::run_windows` holds no path that starts a program, and a run's lock is `Unsupported` where a file has no device and inode.
  - Why: a command needs a group that dies with it and a kernel that confines it, and an unconfined run would let the repository's code do whatever the person can (larry#962, ADR 0270, CWE-250). Each platform is an argument, so Linux tests hold the Windows answer; the build and the smoke script run on `windows-latest`.
  - Test: `executor::run_windows::sim` (`sim_windows_starts_nothing`), `executor::gate::steps::sim` (`sim_a_task_on_windows_is_refused_before_its_clone`), `executor::confine::sim` (`sim_confine_windows_has_no_open_task`), `executor::container::sim` (`sim_container_nothing_proves_one_on_windows`),
  - `executor::gate::tests` (`sim_no_policy_sends_a_prompt_from_windows`), `tui::export::sim` (`sim_export_is_refused_on_windows`), `tests/ci_fallback_job.rs` (`the_windows_job_builds_the_binary_and_asks_it_to_refuse`).
- Every test runs on Windows but those `tests/windows_gates.txt` names, each with its reason and the larry#1068 stage that brings it back; a `cfg` that keeps a test from Windows and that list agree in both directions, on every platform (ADR 0273).
  - Why: a test that is quietly not compiled there reads as green, and a stage could land with nothing that proves it.
  - Test: `tests/windows_gates.rs` (`every_suite_windows_does_not_run_is_listed_and_every_row_is_a_gate`, `a_hidden_gate_a_stale_row_and_a_bad_stage_are_each_refused`, `a_paired_module_an_include_and_an_ignore_hide_nothing`), and in each binary `tests/support/gate_reader.rs` (`the_source_read_for_this_system_is_the_binary_that_runs`).
- A replaced file is durable by one flush of its directory, `sync_directory`, which opens the directory to write on Windows, where a handle opened to read cannot flush. Test: `runtime::journal::durable::rewrite` and `tests/sim_runtime_lifetime.rs` (larry#1068).
