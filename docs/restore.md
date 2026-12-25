---
type: Guide
title: Back up and restore a Larry store
description: How an operator takes a copy of executor.db and puts it back so that a key the copy lacks is never admitted.
resource: /docs/restore.md
tags: [larry, guide, operator, restore, backup]
generated: {by: claude-code, at: 2026-12-24}
verified: {by: claude-code, method: tests/serve_journey/restore.rs and executor::ledger::restore::sim, 2026-12-25}
status: public-alpha
stale_after: 2027-03-24
sources: [larry#1052, ADR 0269, "https://www.sqlite.org/howtocorrupt.html"]
---

# Back up and restore a Larry store

`executor.db` in `LARRY_STATE_DIR` holds the tenant keys, routes, limits and receipts' rows. It is
a SQLite database with a log beside it (`executor.db-wal`), so it is never one plain file to copy.

## Back up

- With every larry process stopped: copy `executor.db`, and `executor.db-wal` and `executor.db-journal` when they are there, together.
- While larry runs: `sqlite3 "$LARRY_STATE_DIR/executor.db" ".backup '/backups/executor.db'"`.

## Restore

1. Stop `larry serve` and every session on this state directory. A restore beside one is refused,
   but for a host started by a larry older than this command: it is not noticed, so stop it yourself.
2. Run `larry restore /backups/executor.db`. It prints the store it `restored` and where it kept the
   one it `replaced`, `null` when there was none.
   Run it as the user `larry serve` runs as, which owns `executor.db`. Any other user is refused, root too,
   and told which user to run it as. When `executor.db` is a link, it is the owner of the state
   directory who runs it, and the restored store takes the place of the link.
3. Start `larry serve`. It admits the keys of the backup and no other.

The backup is checked first; one that is damaged, from a newer larry or no larry store changes
nothing. A `-wal` or `-journal` beside the backup is read as part of it, so never put a new backup
beside an older one of those. Remove `executor.db.replaced` once you no longer need it: the next
restore overwrites it.
The store is put back whole, the reports of its runs included. Run journals stay as they are.

## From a state directory Windows larry refuses

Larry on Windows refuses a state directory, or a file in it, that others may open or that an elevated
program made. Change no access list: let larry make a new one and bring the store along.

Bring it only when nobody else could have written to the old folder. Larry cannot show what they changed:
`keyed_tenants`, which `larry serve` prints, counts tenants and does not show a replaced key, route or
policy. If you are not certain, start afresh: name a new folder and issue the keys and routes anew.

1. Stop every program that has the old store open.
2. Set `LARRY_STATE_DIR` to a folder that does not exist yet, or rename the old folder.
3. Run `larry restore <old folder>\executor.db`. Rows that are still in the log beside it come too, and
   the old folder is only read. If the old file cannot be read, it is open to administrators alone: run this
   one command from an elevated prompt. The new store is yours all the same.
4. Start `larry serve`.

The reports come along, as rows of the store. Run journals stay in the old folder. The journal key file is outside it and stays in use. A refused
key file is replaced the same way, by a new one; receipts then start with `larry key rotate`.

## Never copy over the live file

`cp backup.db state/executor.db` leaves the old log beside the new file, and SQLite would read the
old keys back. Larry refuses such a store and names this command, and a running host stops
admitting the keys the copy lacks within about a second. Run `larry restore` with the same backup.
`sqlite3`'s `.restore` into the live store is treated the same way. A copy whose tenant keys are the same as the store's is not noticed, and may be damaged. Do not
open the store with `sqlite3` after such a copy: that can write the old keys into it.
Never put a new `executor.db` beside an old `executor.db-journal`: SQLite would write the old pages into it.
[ADR 0269](/docs/adr/0269-a-store-is-restored-by-one-command.md) lists what cannot be detected.
