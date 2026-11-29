---
type: ADR
title: "ADR 0182: every command is confined by default, with the network closed"
description: "A command reads the system, the PATH directories and its workspace, writes its tree and scratch directory, and opens no socket without a task grant. Only the operator's local opt-out runs it open, and the receipt says so."
resource: /docs/adr/0182-every-command-is-confined-by-default.md
tags: [larry, adr, confinement, security, executor, landlock, seccomp, seatbelt]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy on oracle, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#498, larry#475, CWE-200, CWE-250, CWE-284, Linux landlock(7), seccomp(2), logicalworks-crates#1075]
---

## Status

Accepted. It replaces ADR 0092 (the walk beside the state directory) and the
open place of ADR 0088. It replaces the open reads and open network of ADR 0046
and ADR 0081. ADR 0081's two refusals stay: the state directory and the
executor's environment.

## Context

A `larry exec` task with no brief ran its commands with the whole filesystem and
network of the user. The commands build and run the code of the cloned
repository, which nobody vetted. A confined command could read every file but
the state directory and could send it out.

## Decision

1. Every command runs confined: `exec`, MCP, ACP, a terminal session and
   `eval`, a proof's journeys and numbers included (ADR 0179). One grant stays:
   under `model.command`, which no default policy
   holds, `larry acp` in a proven container and the session path of
   `larry eval` run on the host, as before (ADR 0035, ADR 0159).
2. Reads are an allowlist: the system directories, each `PATH` directory that is
   not the home or an ancestor of it and does not touch the state directory, and
   the workspace. The home is never listed.
3. Writes go to the tree and the scratch directory only.
4. The network is closed. A task asks with `"network": true` and the policy's
   `net.egress` decides. A granted Linux command still opens no `AF_UNIX`
   socket.
5. Linux: Landlock for paths, a seccomp filter for sockets and `io_uring`.
   macOS: Seatbelt through `sandbox-exec`.
6. `LARRY_EXEC_OPEN=1` is read by a local door only. It never opens a task with
   a brief or an MCP task. The report seals `confinement: {mode, network}`.
7. A host that cannot confine refuses the task typed and runs nothing.

## Rejected

- `unshare --net`: Ubuntu 24.04 AppArmor refuses unprivileged user namespaces.
- Landlock network rules: `setpriv` 2.41 has none, and they cover TCP only.
- Keep the open reads and deny `~/.ssh` and friends: a deny list misses the
  next secret.

## Consequences

- A tool kept in the home and not on `PATH` is not readable. Add its directory
  to `PATH`.
- A build that downloads must ask for the network.
- Apple marks `sandbox-exec` deprecated. Nova replaces it
  (logicalworks-crates#846).
- macOS name lookup and signals keep the limits of ADR 0089.

## Reverse when

Nova runs these commands. Then it holds the same four rules, and the journey in
`tests/e2e_journey/confine_default.rs` measures them.
