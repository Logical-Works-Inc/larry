---
type: ADR
title: "ADR 0165: a paint wraps only what changed, and a paste is read to a bound"
description: "Each transcript entry keeps its wrapped rows for one width, a paint walks only as far back as it shows, and a paste is filtered in one bounded pass."
resource: /docs/adr/0165-a-paint-wraps-only-what-changed.md
tags: [larry, adr, tui, paint, paste, bounds]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#523, larry#475, larry#337, larry#605, INVARIANTS.md]
---

## Status

Accepted. Number 0165: open work holds 0163 and 0164.

## Context

Each `draw` wrapped every entry again, and Page Up wrapped them once more. A paste was
copied and sanitized whole before the 64 KiB cut.

## Decision

- `tui::rows::Log` holds the entries and, beside each, its last wrap for one width: the
  row count, and the rows while they are kept. An entry is never changed in place.
- A paint walks from the newest entry back only as far as the rows it shows. Page Up does
  the same.
- At most 32,768 rows are kept after a paint, entries on screen aside. The entries farthest
  from the screen drop their rows first and keep their count. A paint drops every wrap of
  another width.
- `style::sanitize_paste` reads CR LF and CR as LF, filters and cuts in one pass. It holds
  at most the composer's room and reads at most 128 KiB, twice the bound.

## Measured

Debug build on the build boxes, before and after, both on base 9b0bd33:

- 512 entries of 64 KiB each, 40 repaints (Toronto): p50 4.38 s to 66 us, p99 5.37 s to
  99 us, 37,294,080 rows wrapped to none, peak RSS 201,552 KiB to 41,424 KiB.
- The shipped binary over 12 pasted tasks of 60 KiB, 30 keys (Oracle): echo p50 251 ms to
  29 ms, p99 300 ms to 60 ms, peak RSS 19,088 KiB to 22,160 KiB.
- The same journey on base 7cf17d1, after larry#656 stopped a row save per key: echo
  p50 2.0 ms, p99 3.6 ms, peak RSS 22,696 KiB (Oracle).

## Rejected

- One joined row list for the whole transcript. Every push, drop and resize rebuilds it.
- Keep every wrapped entry. A full transcript is about 930,000 rows, which the old code
  held on each paint; keeping them would hold that peak for the whole session.
- Cut a paste at 64 KiB before the filter. A paste of CR LF lines, or one with characters
  the filter drops, would keep less than the composer holds.

## What this does not do

- The terminal reader holds a whole bracketed paste before Larry sees it.
- A new width, scrolled far up, wraps every entry between the bottom and the screen once.

## Consequences

A paste that is more than half dropped characters past 128 KiB is cut, and the person is
told. A session keeps up to 32,768 rows more than before.

## Reverse when

Measured memory of the kept rows matters on a 1 GB host: lower the bound. Entries start to
change in place: drop that entry's wrap with the change.
