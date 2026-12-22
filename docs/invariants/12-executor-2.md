---
type: Invariants
title: Larry invariants, Executor, part 2 of 3
description: The Executor, part 2 of 3 rules of INVARIANTS.md, one rule per line.
resource: /docs/invariants/12-executor-2.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-21}
verified: none
reviewed: {by: claude-code, method: rules moved from 05-workspace-1.md word for word, larry#1054}
status: public-alpha
stale_after: 2027-01-21
sources: [/INVARIANTS.md, larry#871, larry#1054]
---

# Larry invariants: Executor, part 2 of 3

- Each executor task's runtime journal is `journals/<task>.journal` under the state directory and is removed once the task returns, kept when the store refused it; a host's first start, after the reap, sweeps the workspaces and recovers at most 1024 journals, its later starts read neither,
  - and a keyed run on a started host settles its own run's journal under its run lock first, so a task's start never grows with leftover state (larry#500, ADR 0230; `executor::sim_secondary` `sim_a_host_recovers_leftovers_once_and_later_starts_read_none`, `sim_a_keyed_retry_on_a_running_host_answers_from_a_sibling_journal`); the recovery takes,
  - fewest failed attempts first and then in name order, those whose run is not live, the attempts of each journal it kept being a `recovery_attempts` row in the ledger, so journals that keep failing never fill the window ahead of a fresh one and take turns (larry#866, ADR 0247;
  - `executor::recovery::sim::window::sim_kept_journals_never_starve_a_fresh_one_past_the_window`), a run being live while a process holds its journal's lock (a held lock is skipped): replayed, restored with an owner that reaches nothing, ticked once so the reservation settles as `OutcomeUnknown` under `RequiresHuman`, and kept as `<task>.recovered`,
  - or `<task>.refused` only when its bytes are refused (`RuntimeError::refuses_the_record`); any other fault (device, clock, setting, capacity) keeps it a journal, reported as one typed `"recovery":"kept"` line on stderr, for the next start, a run lock that cannot be opened (a directory, a closed mode or a FIFO in its place, opened non-blocking)
  - proves nothing, so its run reads as held, the reap signals none of its groups and keeps its rows, recovery keeps its journal with that same line and the start goes on (larry#591, ADR 0149; test `tests/executor_journey/lock.rs` (`an_unopenable_run_lock_never_refuses_the_next_run`),
  - `executor::recovery::sim::sim_an_unopenable_run_lock_reads_as_held_and_keeps_its_journal`), a retry that opened a journal already there keeps it whatever its own failure, and a `.refused` journal is evidence a keyed retry answers from, as `.recovered` is (larry#394, ADR 0094).
  - Why: a kill -9 mid-task must lose no acknowledged fact, recovery must never run a dead task's body again (larry#75, ADR 0023), and a task name is one run id with no process id in it, so liveness is the journal's own lock rather than a pid a container can reuse (larry#182 defect 3, ADR 0037). Test:
  - `tests/executor_journey.rs` (`a_kill_9_mid_task_leaves_a_journal_the_next_start_restores_without_rerunning`, `a_passing_and_a_failing_command_report_their_exit_codes`), `tests/executor_idempotency_journey.rs` (`a_killed_run_with_a_key_answers_from_its_recovered_journal_and_runs_nothing`,
  - `a_keyed_retry_after_a_recovery_fault_runs_nothing_and_keeps_the_journal`), `executor::recovery::sim::sim_each_recovery_fault_class_keeps_or_sets_aside_its_journal`, `executor::recovery::sim::the_gate_keeps_a_leftover_journal_on_any_failed_retry`, `tests/sim_crash_restore.rs` (`sim_two_tenants_journals_stay_separate_across_a_crash`).
  - The workspace sweep's probe takes the run's lock before it reads whether the journal exists, so a run that finishes as it is probed never has an empty journal made in its place (larry#460); test `executor::recovery::sim::sim_a_run_finishing_as_the_sweep_probes_it_leaves_no_journal`,
  - `tests/executor_idempotency_journey.rs` (`many_execs_at_once_on_a_fresh_state_dir_all_finish`). A keyed run takes that lock first, reads its kept report and its recovery evidence only under it, and keeps its sealed report before it removes its journal; a report the store refuses keeps the journal,
  - a keyed retry beside a live run is `ExecError::StillRunning`, and a lock won on a removed file is not held (larry#834, ADR 0227, IETF idempotency-key draft section 2.6).
  - Test: `tests/executor_idempotency_journey.rs` (`a_report_the_store_refuses_never_runs_the_command_again`, `a_keyed_retry_beside_a_live_run_is_refused_as_still_running`), `executor::gate::sim_steps::sim_a_keyed_body_runs_once_whatever_the_store_refuses`, `executor::recovery::sim::sim_a_lock_won_on_a_removed_file_is_not_held`.
  - The state directory and `ws`, `ws/<task>` and `journals` below it are made only by `executor::ledger::private_tree`, mode 0700, and one already there with a group or other bit is narrowed. Why: they hold every tenant's work trees and journals, and another user of the host read them under umask 022 (larry#782, CWE-732, ADR 0212).
  - Test: `tests/executor_journey/state_modes.rs` (`exec_keeps_its_state_tree_owner_only_under_an_open_umask`, `exec_narrows_a_state_tree_an_earlier_release_left_open`).
- Executors sharing a state directory open and migrate the ledger at once, and every wait is the store's own sleeping busy handler under its 60 s bound (`lgwks_deps::sqlite`: busy timeout before WAL, each migration step one immediate transaction), never a lock loop of Larry's (ADR 0100). A `killpg` refused with `EPERM` is repeated, and a group is probed,
  - until 5 s have passed on the one `lgwks_runtime::clock::Clock` the caller built with `runtime::instant::live_clock` (the ledger's reap takes that clock from its caller, and the saboteur sim drives the same wait on a virtual clock its probe advances, larry#308), never on a count of yields, then confirmed by the group-gone probe;
  - on a wall clock each wait sleeps a backoff from 100 us doubling to 10 ms, clipped to the bound left, so a group that never goes away costs at most 520 probes, and a virtual clock yields so the sims spend no real time (larry#427).
  - A cancel or a deadline kill that lands before the command's group exists (on Linux the `setsid` wrapper makes it after `spawn` returns, so the first `killpg` finds nothing and reads as gone) is repeated every 25 ms slice until the leader's status arrives,
  - and ends as `ExecError::GroupSurvived` once the 5 s bound has passed on the injected clock with the leader still running, never as a wait for the whole command (larry#442, ADR 0108).
  - Why: concurrent first opens failed "database is locked" until logicalworks-crates#872 and #873 landed in the store; a lock loop beside it spun a core per waiter and starved the holder (larry#398), and a probe count measured yields, not time, so a loaded host ended the wait early and an idle one late (larry#214, larry#268);
  - Darwin refuses a group holding a zombie with `EPERM` while BSD sends no member the signal (larry#131). Test: `executor::ledger::tests::concurrent_first_opens_of_one_fresh_ledger_all_succeed`, `executor::ledger::sim::sim_a_ledger_write_on_a_busy_store_waits_without_spinning`,
  - `executor::run::group::sim_group` (`sim_the_group_gone_wait_ends_on_the_injected_clock`, `sim_a_group_that_never_goes_away_stops_at_the_bound`, `sim_the_eperm_retry_ends_on_the_injected_clock`, `sim_the_group_wait_backoff_probes_a_bounded_number_of_times`, `sim_a_group_not_yet_made_is_signalled_again_until_the_status_arrives`,
  - `sim_a_leader_whose_waiter_ended_reports_the_fault_and_signals_nothing`), `executor::session::sim::sim_esc_before_during_after_command`, `tests/executor_journey.rs` (`two_tasks_at_once_never_share_a_workspace`, `a_timed_out_command_has_its_whole_group_killed`).
- Every test wait ends on its event or on one deadline: a ledger witness ends when its run drops its guard, on unwind too, and at `GROUP_PROBE_DEADLINE` on `larry_runtime::live_clock`; a ledger read refused while its writer holds the lock is retried inside `deadline::PATIENCE` and the last cause is the failure;
  - the scripted gateway's wake-up is a connect and a drop, so a server that hung up first fails no passed run (larry#659; `executor::sim_gateway::sim_the_gateway_wake_survives_a_server_that_hung_up_first`).
  - Why: a count measures the scheduler, so a loaded host decides the pass, and a panic that skipped the witness's flag left the scope waiting forever (larry#294, ADR 0053). Test: `executor::session::sim::sim_a_panic_inside_run_command_ends_the_witness_and_reports_the_panic`, `tests/executor_journey.rs` (`sim_live_group_pid_answers_after_two_busy_reads`),
  - `tests/support/deadline.rs` (`a_wait_whose_reads_keep_failing_names_the_last_cause`).
- A journey's fixture repository runs no background git: `maintenance.auto=false` and `gc.auto=0` are set before its first commit, so only the executor can change a tree a journey hashes. Why: `git commit` forks `git maintenance run --auto --detach`, whose object-database lock flaked the origin digest on a docs-only PR (larry#138, ADR 0007).
  - Test: `tests/executor_journey.rs` (`a_fixture_origin_starts_no_background_maintenance`, `a_hostile_command_leaves_the_origin_byte_identical`).
