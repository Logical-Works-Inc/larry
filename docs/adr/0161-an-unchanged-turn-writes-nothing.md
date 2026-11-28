---
type: ADR
title: "ADR 0161: an unchanged turn writes nothing"
description: "The session row is written only when the frame differs from what this terminal last wrote to it."
resource: /docs/adr/0161-an-unchanged-turn-writes-nothing.md
tags: [larry, adr, tui, sessions]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#656, larry#256, larry#639, /docs/adr/0133-tui-sessions-persist.md]
---

## Status

Accepted. Number 0161: `main` holds up to 0157, open PRs #661, #657 and #665
hold 0158, 0159 and 0160.

## Context

The driver saves after every turn that heard a key (ADR 0133). The composer is
no part of the stored frame, so each keystroke wrote the same transcript, pane
and receipts again. A row may hold 4 MiB. Through the shipped binary on Oracle,
20 keys in a session of 3,905,781 bytes wrote the row 20 times, and a key took
p50 340.7 ms and p99 416.7 ms to echo.

## Decision

`SessionStore` keeps the frame it last wrote to the row it holds. `save_app`
returns before encoding when the new frame is equal. A switch of rows forgets
it, so the first turn on the new row is written.

A turn that changes the frame is still written in that turn, so a kill -9 still
loses at most the turn in flight. A terminal that changes nothing no longer
moves the stamp, so it learns that another terminal took the row at its next
changed turn, before it writes anything.

## Consequences

The same journey with this change: 0 row writes for the 20 keys, p50 256.7 ms
and p99 318.0 ms (one run of 20 keys each). The rest of that echo time is not
the row write, and its cause is not measured. The terminal holds one more copy
of the frame, at most the frame's own bound.

Rejected: a dirty counter on the frame, which every change would have to bump
and one missed path would lose a turn on kill. Rejected: a hash of the encoded
row, which still encodes up to 4 MiB on every key.

A frame comparison that costs more than the write it avoids reverses this.
