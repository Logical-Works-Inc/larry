---
type: ADR
title: "ADR 0232: receipts are sealed over JCS bytes"
description: Why Larry writes RFC 8785 bytes itself and builds no value tree of a report until its seal has passed.
resource: /docs/adr/0232-receipts-are-sealed-over-jcs-bytes.md
tags: [larry, adr, executor, receipt, signature]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: RFC 8785 vectors through the shipped binary red then green; old and new binaries verified each other on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#503, larry#86, logicalworks-crates#1184]
---

# 0232: receipts are sealed over JCS bytes

Status: accepted, 2026-11-29 (larry#503).

## Context

The receipt said its signed bytes were RFC 8785. They were one JSON library's own printing, and
the only test was a round trip. A seal made by an RFC 8785 library over the RFC's own sorting
sample was refused. `larry verify` also built a value tree of the whole report, twice for the key
lookup and once for the check, before it knew the seal held.

## Decision

- `executor::canon` writes the RFC 8785 bytes as the text is parsed: names in UTF-16 order,
  numbers as ECMAScript writes them (a tie takes the even digit), a name given twice refused.
- Sealing and verifying use that one writer. The value tree is parsed from the signed bytes, after
  the signature passes. The key id lookup reads past every member but `receipt`.
- An object holds at most 4,096 members and a `receipt` member at most 4,096 bytes. A body past
  the first bound is left unsealed and unaccepted.

## Consequences

- MEASURED on the Oracle box, dev profile, 32 runs each, a 207,334,633 byte report. Peak RSS of
  `larry verify`: 647,988 KiB before and 446,248 KiB after with `LARRY_RECEIPT_KEY`; 650,960 and
  448,724 KiB with the state directory.
- That report is slower to check with `LARRY_RECEIPT_KEY`: p50 1.38 s before and 2.01 s after,
  p99 1.42 and 2.60 s, because the tree is now parsed after the check. With the state directory
  p50 is 2.59 s before and 2.60 s after. A 1,272 byte report: p50 13.8 and 13.6 ms.
- A report sealed by the build before verifies under this one and the reverse (8 of 8 checks).
- The canonical bytes are held whole beside the report, because `lgwks_std::sign` takes the record
  as one slice (logicalworks-crates#1184). RSS is bounded by a multiple of the 256 MiB report cap,
  not by a constant.
- Reverse when `lgwks_std::sign` verifies a record fed in pieces: hash the bytes as they are
  written and drop the second buffer.

## Rejected

- Drop the RFC 8785 claim: a third party could still not check a receipt with its own tools.
- A canonicalizer crate: a new dependency for one writer.
- Build the tree during the first pass: faster on a large report, and it gives an unsigned input a
  whole tree again.

## Falsifiers

- `tests/receipt_journey/jcs.rs` (`jcs_vectors_are_byte_equal`).
- `executor::canon::sim`.
