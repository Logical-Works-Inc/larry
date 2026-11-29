---
type: ADR
title: "ADR 0190: a payload is bound by its streamed digest"
description: Why the E65 payload field takes the digest its owner streams, under its own byte bound.
resource: /docs/adr/0190-a-payload-is-bound-by-its-streamed-digest.md
tags: [larry, adr, contracts, binding, payload, executor]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: a_session_whose_document_passes_the_field_bound_runs red then green; contracts, runtime, executor library and ACP tests on the build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#481, larry#475, larry#514, E65]
---

# 0190: a payload is bound by its streamed digest

Status: accepted, 2026-11-28 (larry#481).

## Context

`EffectTarget::new` refused every field over 65,536 bytes, the payload included. A file write, an
attachment or a task document past that size could not be bound, so it could not run. Through the
shipped binary, `larry acp` refused a legal 63,000-byte instruction: JSON writes each line break as
two bytes, so the session document passed the bound.

## Decision

- `PayloadHasher` takes the payload in the pieces its owner reads and gives a `PayloadDigest`.
  `EffectTarget::new` takes that digest. There is no other way to make one, so no owner can pass a
  digest under another domain.
- One effect's payload is at most 268,435,456 bytes, the folder snapshot bound (larry#514). Past it
  the refusal is `PayloadTooLarge` and the hasher is spent.
- The bytes hashed do not change: the field domain, the payload's place, the payload. A binding in a
  journal written before verifies.
- The other five fields keep 65,536 bytes.

## Consequences

- A session whose document passes 64 KiB runs. The bounds on a task and an instruction do not change.
- The memory used to bind does not grow with the payload.
- An owner hashes at each time it resolves, so the cost of an effect grows with its payload.
- MEASURED on the Oracle build box, test profile, 64 samples: 10 MiB bound p50 17.5 ms, p95 27.6 ms,
  p99 52.1 ms, peak RSS 13,264 KiB with the payload held. ESTIMATE from that p50: 0.45 s for each
  resolve at the 256 MiB bound.
- Reverse if a person waits on that hashing at an approval. Measure p99 from submit to reach on the
  largest payload a host sends, then hash on more than one thread.

## Rejected

- Raise the one field bound: every identity field would grow with it, and the owner would still hold
  the whole payload to hash it.
- Take a `ContentDigest` the owner computed: the domain and the bound would live in each owner, and
  a plain content digest could pass as a payload field.

## Falsifiers

- `crates/larry-runtime/tests/sim_large_payload.rs`
  (`a_ten_mib_payload_binds_and_one_changed_byte_is_payload_changed`).
- `crates/larry-contracts/tests/sim_payload_digest.rs`, 256 seeds and the bound.
- `tests/acp_harbor_journey.rs` (`a_session_whose_document_passes_the_field_bound_runs`), which
  failed on the code before.
