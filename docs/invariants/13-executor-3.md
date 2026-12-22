---
type: Invariants
title: Larry invariants, Executor, part 3 of 3
description: The Executor, part 3 of 3 rules of INVARIANTS.md, one rule per line.
resource: /docs/invariants/13-executor-3.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-21}
verified: none
reviewed: {by: claude-code, method: rules moved from 05-workspace-1.md word for word, larry#1054}
status: public-alpha
stale_after: 2027-01-21
sources: [/INVARIANTS.md, larry#871, larry#1054]
---

# Larry invariants: Executor, part 3 of 3

- One command's leftover never refuses a later run: a workspace is removed only after every directory beneath it is reset to owner rwx through descriptors held from the workspace's parent, so every name is resolved from the directory it was listed under and a mode is never changed by path: a link swapped in for a listed name is kept as it is,
  - reported as one typed event, and the walk goes on, and a name that vanishes before it is judged is skipped; a sweep entry that still fails or whose liveness probe errors is kept, reported as one typed JSON event on stderr and skipped; a journal lock probe error is its own typed answer, never "dead", and a stat error is never "absent". Why:
  - a command that left a directory mode 000 made the workspace undeletable, the dropped error stranded it, and the next start's sweep refused every run, while a probe error read as dead would have removed a live run's workspace (larry#334), and a mode change by path followed a link swapped in after its check, changing a file outside the tree (CWE-367, CWE-59,
  - larry#366). Test: `tests/executor_leftovers_journey.rs` (`a_command_that_leaves_a_directory_read_only_never_stops_the_next_start`, `a_stranded_workspace_that_lost_its_permissions_is_swept`, `a_journal_lock_probe_that_errors_keeps_the_runs_workspace`),
  - `executor::workspace::sim` (`sim_a_link_swapped_in_between_the_check_and_the_reset_keeps_the_sentinels_mode`, `sim_a_link_found_where_a_directory_was_is_one_typed_event_and_the_walk_goes_on`, `sim_an_entry_that_vanishes_as_the_walk_reaches_it_is_skipped`, `sim_a_refused_workspace_is_one_typed_fault_and_the_sweep_goes_on`,
  - `sim_a_probe_error_keeps_its_workspace_and_the_sweep_goes_on`), `executor::recovery::sim` (`sim_a_probe_error_is_typed_and_never_dead_or_absent`). A secondary fault never replaces the primary outcome and is never dropped: a run lock or journal that cannot be removed and a record that cannot be sealed after a failed task, a stranded or kept workspace,
  - a kept journal or link, a destroyed work tree and an MCP or ACP reply that cannot be encoded are each one typed event carrying its state directory on the `Faults` channel the settings own (the TUI claims it for its frame; unclaimed or refused events are one JSON line on stderr, and lost lines are counted on the next),
  - stranded trees are counted per channel, a destroyed tree ends `Failed` and the person is told, and a clock before the epoch is `ClockBeforeEpoch`, never `authority_expired`. Why: a cleanup that failed beside a failure vanished, one count mixed every state directory, and a person was told nothing about a removed tree (larry#515, ADR 0169). Test:
  - `tests/secondary_fault_journey.rs` (`sim_a_failed_run_reports_each_secondary_cleanup_fault`), `executor::sim_secondary` (`sim_a_failed_body_whose_record_is_refused_reports_the_record`, `sim_a_clock_before_the_epoch_refuses_the_lease_as_a_clock_fault`, `sim_each_kept_entry_of_a_start_is_one_event`),
  - `faults::tests` (`sim_a_lost_operator_line_is_counted_on_the_next_one`, `sim_each_state_directory_counts_its_own_stranded_trees`, `an_event_names_its_state_directory`), `executor::island::sim` (`sim_a_destroyed_work_tree_is_told_to_the_person_and_the_host`), `mcp::wire` (`a_reply_that_cannot_be_encoded_is_one_typed_event`),
  - `tui::worker::tests` (`a_secondary_fault_reaches_the_frame_as_a_message`). The terminal shows each fault as its own warning beside the task's answer, never in its place (larry#814; `tui::sim_queue` `sim_a_fault_never_replaces_the_answer`, `tests/e2e_journey/read.rs` `tui_journey_a_secondary_fault_never_replaces_the_answer`).
- A command's output drain ends on its status: once its process group is confirmed gone, a stream with nothing buffered that a child outside the group still holds open is a typed refusal and the run ends, and a stream still delivering bytes past `DRAIN_GRACE` is the same; each stream is a socket pair with a read timeout,
  - so no reader is joined without a deadline, and the grace is read on the command's own `lgwks_runtime` clock, never `Instant` or `SystemTime`, ending at the first reading at or past it (larry#516, SD-4; test `executor::run::sim_drain::sim_drain_grace_on_one_seed_gives_one_open_flag`).
  - The workspace diff waits for its git child on every return once the child has started, whichever stream failed (larry#620, ADR 0148, CWE-404; `executor::workspace::sim` `sim_a_failed_diff_stream_leaves_no_child_behind`, `sim_a_failed_diff_stderr_is_typed_and_leaves_no_child_behind`).
  - Why: a child that called `setsid` and kept the pipe held the join past the timeout and past Esc, so the executor hung with its group already dead (larry#334). Test: `tests/executor_leftovers_journey.rs` (`a_child_that_left_the_group_and_holds_the_pipe_ends_the_run`).
- A program the host cannot execute is a typed refusal on every platform, never an exit code: `command_for`, the one spawn owner, reads the program as execve(2) would before it wraps it in `setsid` or the confinement (execvp's PATH walk, the kernel's own execute permission, the `#!` interpreter chain, on Linux the ELF header, its loader and `binfmt_misc`,
  - on macOS a Mach-O executable for a CPU the host loads, x86_64 on Apple silicon only with Rosetta) and answers `ExecError::Spawn` with ENOENT, EACCES, ENOEXEC, ELOOP or EBADARCH naming it, so no file is handed to `/bin/sh` and a session stops at the task instead of scoring it rejected;
  - a relative path with a slash inside a confined tree names a file the model writes and stays the wrapper's judgement, and a verifier that ran and failed, exit 126 and 127 included, is still a rejection.
  - Why: `setsid` and the confinement wrappers answered an exec failure with an exit code of their own, which a session read as the verifier's judgement (larry#598, ADR 0145; larry#631, ADR 0154). Test: `executor::confine::sim::session` (`sim_the_lookup_answers_as_the_kernel_does`, `sim_a_program_missing_from_path_is_refused_typed`,
  - `sim_a_confined_program_the_host_lacks_is_refused_typed`), `executor::run::program::tests` (`sim_the_interpreter_line_is_cut_as_the_kernel_cuts_it`, `sim_an_elf_image_is_judged_by_its_headers`, `sim_a_binfmt_misc_registration_takes_only_its_own_files`, `sim_a_mach_head_runs_only_for_a_cpu_of_this_host`).
