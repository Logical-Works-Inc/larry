---
type: ADR
title: "ADR 0229: a record holds its payload as it is"
description: How a journal record carries payload bytes, and how older records are read.
resource: /docs/adr/0229-a-record-holds-its-payload-as-it-is.md
tags: [larry, adr, runtime, journal, codec]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the sim red on the source of main then green; runtime tests, journal and recovery tests and both formats timed on one build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#493, larry#475, larry#487, ADR 0023, ADR 0193]
---

# 0229: a record holds its payload as it is

Status: accepted, 2026-11-29 (larry#493).

## Context

Each journal record was one JSON object with the payload as a number array, about 3.6 bytes for
each byte of text. The store's 64 MiB ceiling, every sync and every restore paid for it.

## Decision

- A record body is one format byte, the length of its other parts as four little-endian bytes,
  those parts as JSON and then the payload as it is.
- The version byte and the keyed tag around the body are unchanged, so the tag covers the format
  byte, the length, the parts and the payload.
- A body without the format byte is the older JSON object and decodes as before. It is not
  rewritten; a retirement writes what it keeps anew in the new shape.
- A record holds its payload once: both places or neither is a typed codec refusal.
- The codec is its own module, `journal::durable::record`.

## Measured

1,000 records of text payload, one build box, the two shapes run back to back, restore is the
median of 5, test profile.

| Payload | Bytes per record before and after | Restore before and after |
|---|---|---|
| 64 B | 480 and 305 | 17.7 ms and 9.8 ms |
| 1,024 B | 3,968 and 1,265 | 89.0 ms and 24.7 ms |
| 16,384 B | 59,749 and 16,625 | 836 ms and 134 ms |

At 16,384 B that is 19 and 121 MB of payload replayed each second.

## Consequences

- A binary from before this change cannot read a record written after it.
- A record is no longer one text document; a tool that reads the file must unframe it.
- Reverse if the other parts, still JSON, become the larger cost of a restore. Measure restore time
  at the 64 B payload.

## Rejected

- Base64 in the JSON: a third more on disk, and replay still parses and decodes every byte.
- `lgwks_std::wire` (rkyv): its own documentation promises no stable layout or migration for stored
  data.
- A hand-written binary codec for every part: a second encoding of the contract types for a saving
  only the payload needs.

## Falsifiers

`crates/larry-runtime/tests/sim_keyed_journal.rs` (`sim_a_record_holds_its_payload_once`, 20
seeds). On the source of main, seed 0 did not hold the command's payload bytes.
