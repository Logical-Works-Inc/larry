---
type: ADR
title: "ADR 0269: a store is restored by one command"
description: Why larry restore is the one way to put a copy of executor.db back, and how a copy written over the live file is refused by a token that the file and its log both name.
resource: /docs/adr/0269-a-store-is-restored-by-one-command.md
tags: [larry, adr, executor, ledger, serve, security, restore]
generated: {by: claude-code, at: 2026-12-24}
verified: {by: claude-code, method: "executor::ledger::restore::sim, serve::watch::sim and tests/serve_journey/restore.rs, red then green, 2026-12-24"}
status: proposed
stale_after: 2027-06-24
sources: [larry#1052, larry#1051, ADR 0040, ADR 0100, ADR 0252, "https://www.sqlite.org/howtocorrupt.html", "https://www.sqlite.org/wal.html", "https://www.sqlite.org/fileformat2.html", CWE-672, CWE-613, CWE-367]
---

# 0269: a store is restored by one command

Status: proposed, 2026-12-24 (larry#1052). Amends ADR 0100 (the lock file) and ADR 0252 (file identity).

## Context

`cp backup/executor.db state/` leaves the old write-ahead log beside the new bytes. SQLite replays
the one over the other, so a key the backup never held is admitted again. Removing the log first
does not help a running host, whose open connections keep the unlinked log. SQLite names both
as ways to corrupt a database ("How To Corrupt", 1.2 and 1.3).

The copy cannot be told by its size, times or salts: a checkpoint also writes the file in place,
and the copied bytes can equal the bytes that were there, the newer keys being in the log alone.

## Decision

- `larry restore <backup>` is the one supported way. It takes `executor.db.lock` alone, copies the
  backup, links followed, and any `-wal` or `-journal` beside it to `executor.db.restore`, and judges the copy: a
  schema version this build reads, larry's tables, `integrity_check`, its log its own. It folds or drops the old store's
  log, keeps the old store as `executor.db.replaced`, renames the copy into place and syncs the folder.
  A crash leaves the old store or the new one, never one file under the other's log. Only
  the owner of the old store may run it, or of the state directory when there is none or it is a link; root is refused for
  another's store, which would become root's. A lock file made by root is given to the directory's owner. A backup under a name the restore clears is refused.
- Every open store holds that lock shared, and `larry serve` holds it for its life, so a restore
  beside a running host is refused, with the store as it was.
- Each change of the tenant keys draws a token, written in one transaction to page 1
  (`application_id`) and to `key_epochs` (schema step 25). A checkpoint then carries it into the file
  and older tokens are let go. The file on disk always names a token its log knows, at every point of
  a checkpoint or a crash; one that does not was written over. The first token of a store from before
  step 25 hashes all its keys.
- SQLite reads a page the log lacks from the file, so a log without `key_epochs` lets a copy vouch for
  itself. Each log therefore holds that page: it is written again, byte for byte the same, after a whole
  checkpoint and by a lease whose log lacks it. Page 1, which tells a copy from before step 25, is
  written with it, but not by a connection's first lease: a refused command must not change the file.
- Settling a token never waits on a lock and gives up after a second: the change is stored either way,
  and a `sqlite3` shell left in a transaction must not hang a revocation or empty a host's reload.
- A lease compares the file's length and times with those it was last judged at, and reads the token
  only when they moved. A mismatch is `ExecError::StoreOverwritten`, naming `larry restore`.
- A connection checkpoints only a file it judged just before: a lease can outlive the file it was judged
  by, and SQLite's own checkpoint, at a commit or a close, would write the old keys and token into the
  copy. So `wal_autocheckpoint` is 0, and a lease checkpoints a log past 4 MiB, a closing connection the rest.
- A file in rollback mode is opened only if every other connection lets it change mode within a second, or five for a file with no schema, such as an emptied one;
  one held exclusively is given up after five seconds:
  those of a host it was copied under never do, and a host's next reload and its drain must not wait a minute for it.
  First opens of a restored store take turns at it under the estate's `executor.db.open-lock`. A turn flushes, so on a slow
  disk one can outlast that second: a command or a start waits for its turn the minute of every later wait.
  Its own second starts with its turn, unless a program refused another open meanwhile: then the line is refused together.
  A running host has the second, or the five, for both, and asks again after a refused reload.
- A running host looks at the file and its log every second, since `sqlite3`'s `.restore` lands in the log.
  When the store went back to an older copy, or is refused, it admits no one, then reloads as SIGHUP does. Its own key commands still wait for SIGHUP.
- A host whose reload failed has no keys and reads again by itself, on a thread its signals do not wait for (larry#1085). It says the
  failure once and its keys once. The pause starts at a second and doubles to thirty; SIGHUP reads at once and starts it anew.
  - Tried again: a store or a turn that somebody else holds. Every error that does not tell, a denied permission among them, waits the thirty seconds.
  - Refused for what it is: a store written over, damaged, from a newer larry, past the key cap or with a damaged key
    row. It is read again only once its file or log changed. Windows tells no change of a file
    through the standard library, so there it is read again at each pause. A read of the last two writes to the log, so for them the token of the
    keys must have changed: a key command there needs no SIGHUP, since a host with no keys has none to protect.
  - A store that is not there is waited for and never made.

## Consequences

- After `larry restore`, no host of this version or later admits a key the backup lacks. After an in-place copy, a store is
  refused or read as the backup; a host already running stops admitting such a key at its next look.
- Issuing or revoking a key now runs a checkpoint, and waits at most a second for a reader to let it.
- The first open of a store with no log writes one page, even for a command that only reads.
- One lease held for long grows the log until the next lease.
- What is not detected, so not claimed:
  - A host started by an older larry takes no lock and has no watch: a restore beside it is not refused
    while it is idle, and it admits its old keys until it stops. Stop it first.
  - A copy that lands in the moment between a judgement and its checkpoint takes the old log.
  - A log begun by another program, beside its write, or by a process that died before it wrote that page,
    lets a copy vouch for itself until larry's next lease; so does a log no connection leased twice,
    for a copy from before step 25. SQLite then mixes the two files.
  - A key change a reader held back leaves the older token valid until the next key change, reload or
    start: a copy with the keys from before that change is not told apart until then.
  - A copy holding the same key state, or made just before the host stops, before any look or lease, is
    served with the copy's keys. Its other tables may mix the two files.
  - `sqlite3`, or an older larry, opened on the store first may fold the old log into the copy.
  - A backup that went its own way through more key changes, copied over a store with no log, reads as
    a later state: a running host takes it up at the next SIGHUP or start.
  - A store from before step 25 is guarded once a host started on it or a key changed.
  - Two different states share a 31-bit token once in 2^31.
- Only `executor.db` is put back. The reports are rows of it. Run journals stay as they are.

## Rejected

- Teaching a rename alone: `mv` leaves the old log beside the new file, the same fault.
- Judging by inode, size or times: a checkpoint moves the times and a copy can keep the size.
- Hashing the file at each lease: its cost grows with the store.
- Reloading at every change of the file: `larry serve revoke` would stop waiting for SIGHUP (ADR 0040).
