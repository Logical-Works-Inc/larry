---
type: ADR
title: "ADR 0166: a paint wraps only what changed, and a paste is read to a bound"
description: "Each transcript entry keeps its wrapped rows for one width, a paint walks only as far back as it shows, and a paste is filtered in one bounded pass."
resource: /docs/adr/0166-a-paint-wraps-only-what-changed.md
tags: [larry, adr, tui, paint, paste, bounds]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#523, larry#475, larry#337, larry#605, INVARIANTS.md]
---

## Status

Accepted. Number 0166: open work holds 0163, 0164 and 0165.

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

Debug builds on the build boxes.

- 40 repaints of 512 entries of 64 KiB, before and after on base 9b0bd33 (Toronto; the
  paint code is the same on main at 74ef89ce): p50 4.38 s to 66 us, p99 5.37 s to 99 us,
  37,294,080 rows wrapped to none, peak RSS 201,552 KiB to 41,424 KiB.
- The same test with this change on main 74ef89ce (Oracle, 3 runs): p50 32 us in each,
  p99 59 us, 61 us and 6,135 us, no rows wrapped, peak RSS at most 40,148 KiB.
- The shipped binary over 12 pasted tasks of 60 KiB, 30 keys, `src/` of main 74ef89ce
  before and of this change after (Oracle, 3 runs each): echo p50 165 to 178 ms before and
  1.2 to 2.0 ms after, p99 232 to 440 ms before and 4.0 to 5.8 ms after, peak RSS 20,276
  to 20,828 KiB before and 22,388 to 22,712 KiB after.
- Command: `cargo nextest run --locked -j 1 --success-output immediate -E
  'test(~draw_latency_with_full_transcript) or test(~a_long_transcript_takes_keys)'`.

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
