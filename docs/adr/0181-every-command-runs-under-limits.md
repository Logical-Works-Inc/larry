---
type: ADR
title: "ADR 0181: every command runs under its tenant's limits"
description: Why each command runs under rlimits from a per-tenant row and, where the host delegates one, in its own cgroup v2 slice.
resource: /docs/adr/0181-every-command-runs-under-limits.md
tags: [larry, adr, executor, limits, cgroup]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: sim_a_first_reads_seed_never_replaces_a_stored_row red then green; limits journey on the Oracle build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#499, larry#475, logicalworks-crates#1175, setrlimit(2), cgroup-v2.rst, CWE-400, CWE-770]
---

# 0181: every command runs under its tenant's limits

Status: accepted, 2026-11-28 (larry#499).

## Context

A command had a wall time bound and nothing else. A fork bomb, a 64 GiB allocation or a
write that fills the disk took down the host and every other session on it.

## Decision

- `executor.db` keeps one `tenant_command_limits` row per tenant (migration 15). The first
  read writes the shipped values and never replaces a stored row. `larry limits
  [name=value ...]` prints and sets it, all words or none. A damaged row runs nothing.
- Every command of a task, a session, an acceptance run and an eval reads that row. No
  limit is a constant at a call site.
- The held start gate of ADR 0167 sets the rlimits with the shell's `ulimit` before it
  becomes the command. A limit it cannot set runs nothing (exit 98).
- On Linux, where the host delegates a cgroup to Larry, each command gets its own cgroup v2
  slice: `memory.max`, no swap, `pids.max` and `memory.oom.group`. The slice is killed and
  removed when the command ends.
- Where the host delegates none, the result says `not_delegated` and why. macOS says
  `unsupported`.
- The result names every limit the kernel says the command passed. Such a command never
  passes, and `larry verify` reads the same member.

## Consequences

- macOS sets file size, open files and processes. It does not set address space or CPU
  time, and the result says `null` for both. Darwin refuses `RLIMIT_AS`. It takes
  `RLIMIT_CPU` and does not enforce it (MEASURED, Darwin 27.3: a shell under a 1 s limit
  used 4 CPU seconds and exited 0). The task timeout still ends a spin there.
- Without a delegated cgroup nothing bounds the memory or task count of the whole command.
  Each process is still held by its own rlimits.
- `processes` is `RLIMIT_NPROC`: it counts every process of the user, and the kernel does
  not hold root to it.
- A passed CPU or file size limit is named from the leader's signal. A shell that turns a
  child's signal into an exit code names nothing, and the command fails on that code.
- The first commands of one process that start at the same time see each other in the
  cgroup. Each one reports `not_delegated` and runs under rlimits only.
- Reverse the shipped values if a real build passes one of them. Reverse the `ulimit` route
  if the workspace gets a safe setrlimit before exec (logicalworks-crates#1175).

## Rejected

- `pre_exec` with setrlimit: it is `unsafe` code, which this workspace forbids.
- A `prlimit` wrapper: Linux only, so macOS would run with no limit.
- `lgwks_std` `CgroupScope`: it creates only under the cgroup mount and sets no limit.

## Falsifiers

`tests/executor_journey/limits.rs` (`a_ten_gib_write_stops_at_the_file_size_limit_and_is_named`,
`a_ten_gib_allocation_ends_under_the_memory_limit`, `a_fork_bomb_ends_at_the_task_limit`),
`executor::rlimit::sim` (`sim_limits_of_every_row_reach_the_commands_own_ulimit`,
`sim_a_first_reads_seed_never_replaces_a_stored_row`, `sim_a_damaged_limit_row_is_refused_typed`),
`executor::cgroup::sim` (`sim_a_cgroup_is_used_only_when_it_is_delegated_to_larry_alone`) and
`executor::run::hold::sim` (`sim_a_command_runs_under_its_tenants_limits`).
