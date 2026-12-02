---
type: ADR
title: "ADR 0246: The one door admits a batch with one sync"
description: Why the runtime's ingress takes a batch of commands from many clients and makes them durable with one journal flush.
resource: /docs/adr/0246-the-one-door-admits-a-batch-with-one-sync.md
tags: [larry, adr, runtime, journal, admission, performance]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: sample of the file sim on macOS (F_FULLFSYNC 90% of samples), the file sim timed alone before and after, runtime package on Oracle, 2026-12-02}
status: accepted
stale_after: 2027-06-02
sources: [larry#817, larry#415, ADR 0184, ADR 0025, "PostgreSQL docs: commit_delay and group commit", "Apple fcntl(2): F_FULLFSYNC"]
---

# 0246: The one door admits a batch with one sync

Status: accepted, 2026-12-02 (larry#817, part of larry#415).

## Context

Every admission synced the journal before it answered (E28), and the estate journal's
`sync_all` is a full device flush (`F_FULLFSYNC` on macOS). One command at a time capped a
runtime at one admission per flush. The 102,400-run file sim spent about 90% of its samples
in `fcntl` on the Mac and ran past 300 s alone, so the commit gate could judge no runtime change.

## Decision

- `Runtime::submit_protocol_all` takes a batch of up to `MAX_READY_WORK` commands, each with
  its own offer, so a host groups commands from many clients and tenants.
- Each command is judged as the one-command door judges it and answered in its place. The
  accepted ones enter the journal's index and the pending set unsynced, then one sync makes the
  batch durable before the call returns. A refused sync takes every one back out of memory; the
  file keeps them and a restore admits each once.
- A question or an answer is admitted on its own sync, since the question book folds it only
  once it is durable. A retirement first syncs what the batch staged.
- `submit_protocol` and `admit` are the one-command case of the same `stage` and `commit`.

## Consequences

- One flush per batch, not per command: the file sim syncs 3,200 times, not 104,000.
- The ack still follows durability, so E28 and the kill -9 guarantees are unchanged.

## Rejected

- Skipping the flush for test scratch on macOS: the sim would no longer drive the shipped
  journal, and `lgwks_bot` offers no flush-free append. Reversed if the estate journal grows a
  process-crash append and the runtime's floor stays `ProcessCrash`.
