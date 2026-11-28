---
type: ADR
title: "ADR 0156: the export kill lands at a byte"
description: "The kill-mid-export journey is killed by the kernel on the write that crosses a fixed byte, never on a clock."
resource: /docs/adr/0156-the-export-kill-lands-at-a-byte.md
tags: [larry, adr, tui, tests, export]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#639, larry#609, larry#613, INVARIANTS.md]
---

## Status

Accepted. Number 0156: `main` holds 0154, and open PRs #629 and #653 hold 0153
and 0155.

## Context

The journey (larry#609) typed `/export big.md` into a 3.8 MiB session and sent
`kill -9` once the folder changed. Each key is one turn, and a turn saves the
whole snapshot, so on a loaded host the typing and the export outran the 30 s
waits. Under 16 busy loops on 4 cores it failed 6 of 6 runs. The kill also
raced the publication, so the journey retried up to 10 rounds.

## Decision

The journey starts `larry` in a shell under `ulimit -f` (`pty::Launch::FileLimit`).
The kernel ends it with `SIGXFSZ` on the write that crosses the limit
(POSIX `setrlimit(2)`, `RLIMIT_FSIZE`). No handler and no destructor runs, so
disk is left as a `kill -9` at that byte would leave it, and one run is enough.

A session of DEL characters is stored in one byte each and exported as a 12 byte
marker, so only the export crosses the limit. The command is pasted, so it is
one turn. The journey then asserts the name is absent, one part file stands,
it is a prefix of the whole export, and the next `/export` sweeps it.

## Consequences

The same load: 50 of 50 pass, 0.6 s a run against 16 to 30 s.

Rejected: a pause seam in the shipped binary, read from the environment. It
ships a test control to every user and still needs a second actor to kill.
Rejected: reading the part file's size in a loop and then killing. The write can
finish between the read and the signal at any load.

The limit is 800 KiB or 1.6 MiB, by the shell's block size, and applies to
every file the terminal writes. If the state database or its log grows past it
before the export, the journey fails at the paste.
That failure, or a release of `larry` that ignores `SIGXFSZ`, reverses this.
