---
type: ADR
title: "ADR 0206: Larry's Linux test scratch sits in memory"
description: Why the one scratch rule takes /dev/shm for the default temp dir, instead of a TMPDIR setting or fewer seeds.
resource: /docs/adr/0206-a-linux-test-scratch-sits-in-memory.md
tags: [larry, adr, tests, speed]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: full suite on the oracle box with the scratch on disk and on tmpfs, and 200 synchronous writes on each, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#789, larry#415, "shm_overview(7)", "tmpfs(5)", "proc(5)", FHS 3.0]
---

# 0206: A Linux test scratch sits in memory

## Status

Accepted, 2026-11-29 (larry#789, part of larry#415). Amends the scratch rule of ADR 0140.

## Context

The full suite must run under 90 s on the Oracle build box. Its seeded sims make state directories, databases
and journals under `/tmp`, which that box keeps on an ext4 disk. Each commit there waits on a disk sync.
Two hundred synchronous 4 KiB writes took 0.411 s on that disk and 0.002 s on tmpfs. The same suite took
254.7 s with scratch on the disk and 156.5 s with `TMPDIR=/dev/shm`, 2780 of 2780 passing both times.

No test cuts the power. `kill -9` keeps what a program wrote on any file system, so the crash tests read the
same bytes from memory. A sync of a scratch buys nothing an assertion reads.

## Decision

`tests/support/scratch_base.rs`, the one rule for where a scratch sits, takes `/dev/shm` when both hold:

- The configured temp dir is exactly `/tmp`, the default that nobody chose.
- `/proc/mounts` shows a tmpfs on top at `/dev/shm` that is writable, runs programs, and is either unsized or
  at least one gibibyte.

Every other case keeps the configured directory, or `/var/tmp` as before. A set `TMPDIR` is a choice and is
kept. macOS has no `/proc/mounts` and is unchanged. Seeds, cases and assertions are the same.

## Rejected

- `TMPDIR` in `.cargo/config.toml`. It moves the compiler's temp files too, names a path macOS does not have,
  and takes a container's 64 MiB mount.
- Fewer seeds or cases. The property is not what costs the time, the sync is, and the budget order forbids
  sampling.
- A tmpfs mounted by the suite. It needs privileges no test should have.

## Consequences

- With the same binaries, back to back on the Oracle box at load 10 to 15, the suite took 474.4 s with scratch
  on disk and 307.6 s and 293.4 s in memory. It is not yet under 90 s; larry#415 stays open.
- Latency numbers that tests print on Linux no longer include a disk sync. A number about durable writes must
  name its own directory on disk.
- Linux tests no longer exercise ext4 behaviour by default. Run the suite with `TMPDIR=/var/tmp` to do so.
- A run that is killed leaves its scratch in memory until the next run of the same name or a restart.

## Reversal

Reverse this when the full suite on the Oracle box, alternated with and without this rule at the same load,
shows less than a tenth of the wall time saved, or when a test fails only because its scratch is in memory.
