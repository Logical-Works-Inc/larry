---
type: ADR
title: "ADR 0274: the store is the person's alone on Windows"
description: Why Larry's state on Windows is made with an access list that names one person, why a wider one is refused and never narrowed, and why Larry makes SQLite's log before SQLite does.
resource: /docs/adr/0274-the-store-is-the-persons-alone-on-windows.md
tags: [larry, adr, windows, security, storage]
generated: {by: claude-code, at: 2026-12-24}
verified: {by: claude-code, method: "the suite on Linux, and its first two forms on windows-latest and windows-11-arm, to 2026-12-25; the way on from a refused directory on Linux not at all and under Wine 9.0 as a hint"}
status: proposed
stale_after: 2027-06-24
sources: [larry#1068, larry#782, larry#1052, logicalworks-crates#1443, larry#1093, ADR 0212, ADR 0269, ADR 0273, "https://learn.microsoft.com/windows/win32/fileio/file-security-and-access-rights", "https://www.sqlite.org/fileformat2.html"]
---

# 0274: the store is the person's alone on Windows

Status: proposed, 2026-12-24 (larry#1068). Amends ADR 0270, under which the store refused to open there.

## Context

The state directory, the store and the journal key hold every tenant's records and secrets. On Unix
they are made with mode 0700 or 0600, and what an earlier release left wider is narrowed (ADR 0212).
Windows has no mode. A file there takes the list of the folder it is in, and what an elevated shell
makes belongs to the Administrators group unless an owner is named.

## Decision

- `src/private.rs` is the one place that makes them, for every system. On Windows it goes through
  `lgwks_std::fs::private`: the list names the person and the system account, the owner is the person,
  and both are set in the call that makes the file. No administrator right is needed.
- What is already there is read back through a handle before SQLite opens any of it: the state directory,
  `executor.db`, and a log, an index or a rollback journal beside it. One that is not shown to be the
  person's alone is `PermissionDenied`, with its bytes as they were and nothing made beside it. A restore
  and the host's watch check the same, and so do a retired run's rows and the journal key file. The
  directory a key file is in is not checked: the file's own list keeps others out of it.
- The message has one way on, whatever made the directory another's too: name a new one, or rename the old
  one, and Larry makes one that is private from the start; then `larry restore` brings the old store along.
  It needs no administrator right and changes no owner and no list. The copy takes the old log, and a
  rollback journal a killed process left, so rows that are only there come too. A key file has its own
  text: a new key. Larry narrows nothing itself, since it cannot say who already read it. A drive that
  keeps no access lists is refused too.
- A file SQLite is deleting answers an open with "access denied" until its last handle is closed, as a
  closed file does. Larry asks through the folder, where Windows tells the two apart, and asks for the file
  again for 2 seconds. Nothing passes by that: a file is read only once its own handle shows it to be the
  person's. One that never goes is refused with its own text, to close the program that holds it. A
  backup whose journal is going is refused at once: a program is writing it (larry#1093).
- A state directory or a store that is a link is refused. The message says to name what it leads to.
- The list and the owner name the person, not the shell. So a store made elevated opens in a normal
  shell, and the other way round, with no question asked.
- What belongs to the Administrators group is refused to an elevated shell too. The estate would accept
  it there, and the same person's normal shell would then refuse what the elevated one had worked on.
- SQLite makes its log and index when they are not there, with no owner named: in an elevated shell they
  would be the Administrators group's. So Larry makes both first, empty, and a rollback journal before a
  change of mode. SQLite takes an empty file for none and uses it, so no file is made by SQLite.
- The last connection to close folds the log into the store, as elsewhere, and then empties it and keeps
  it (`SQLITE_FCNTL_PERSIST_WAL`). No open has to make it again, and opens need no lock among themselves.
- A file is itself by its volume and its number there (`lgwks_std::fs::FileId`), on every system.
- Windows gives no change time through the standard library, so a lease of a pooled connection judges
  the store's file each time there, not only when its stamp moved. A running host opens the store at
  each look, once a second, for the same reason. It has no SIGHUP there, and this look takes up a key command too (ADR 0275).

## Consequences

- A state directory Larry made opens again without a word. One made by hand in Explorer has the
  list of its folder, usually with Administrators in it, and is refused until a new
  one takes its place. Larry cannot show what others changed there, so
  `docs/restore.md` says when to start afresh.
- A program other than Larry that opens the store from an elevated shell, `sqlite3` say, may remove the log and
  leave one that is the Administrators group's. Every shell then refuses the store.
- An idle state directory holds an empty `executor.db-wal` and its index there.
- Windows lets nobody rename or remove a store while SQLite holds it open. The tests that swap a live
  store have no subject there, and `tests/windows_gates.txt` says so.
- `larry limits`, `route`, `key` and the other doors that only read and write the store work there.
  A task is still refused, for want of a kernel confinement, after its state directory is made.
- Linux and macOS keep the modes, the narrowing and the links they had.
- The smoke step of the Windows job uses one store from an elevated and a normal shell in turn. The
  runner's normal shell has the Administrators group for deny only and keeps the High label, so it is
  close to a desktop's normal shell and no proof for one. That sequence is still to be run there.

## Rejected

- To print the `icacls` commands that mend a directory. They name the path as typed, so with `.` in an
  elevated prompt they give a system folder away; they go through a folder others could write to, and may
  follow a link planted there; and no quoting is right for both `cmd` and PowerShell.
- A lock file that opens and closes take in turn, so that none removes the log before the next open: one
  shell that holds it stops every other, and it waits out each busy open in line.
- To give an Administrators group's file to the person: the estate has no call that changes an owner.
- To narrow a wide list as on Unix: whoever it named may hold a copy, and nothing would say so.
- To take the Administrators group as the person: any administrator of the computer is in it.
- To warn and go on: a secret read by another account is not taken back by a line on a screen.

## Falsifiers

- A second account that opens a file of a state directory Larry made.
- A store made in an elevated shell that a normal shell of the same person refuses, or is asked about.
