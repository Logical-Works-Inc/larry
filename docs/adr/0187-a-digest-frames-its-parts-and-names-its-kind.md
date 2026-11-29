---
type: ADR
title: "ADR 0187: a digest frames its parts and names its kind"
description: Why every Larry content digest length-frames its parts under a domain for its kind, and how an older digest is still checked.
resource: /docs/adr/0187-a-digest-frames-its-parts-and-names-its-kind.md
tags: [larry, adr, contracts, integrity, hashing]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: sim_two_splits_of_one_text_digest_differently red then green; contracts and runtime tests on the build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#479, larry#475, CWE-345, BLAKE3 specification section 2]
---

# 0187: a digest frames its parts and names its kind

Status: accepted, 2026-11-28 (larry#479).

## Context

`ContentDigest::over` fed its parts to BLAKE3 with no lengths, so `["ab","c"]` and
`["a","bc"]` gave one digest. Command content, command envelope, event payload and terminal
receipt digests had no domain, so one preimage read as two kinds gave one digest.

## Decision

- `ContentDigest::of(kind, parts)` frames the kind's domain string and then each part,
  every one behind its length (`lgwks_std::hash::Hasher::write_framed`).
- `DigestKind` names each domain: caller parts, command content, command envelope, event
  payload, terminal receipt, consumer origin, consumer prefix and consumer entry.
- A framed digest is written `v2:<64 hex>`. Bare hex is a digest from before this change.
  The mark is the version tag, and it travels with the value.
- A stored record is derived again under the rule its own mark names. An old record
  decodes, is written back unchanged, and a mismatch is still refused.
- `CommandContent::has_digest` checks a claimed digest the way it was computed, so an
  approval journaled before this change still releases its effect after a restore.
- `accept` compares a retry's parents, kind and payload, not two digests that two rules
  may have written.
- The e65 field, resolved and display digests keep their old bytes. Each carries its own
  tag and puts its one variable part last, and journaled intents and `effect_key` hold
  those bytes.
- The e65 command and approval digests are framed. A display is never decoded, so a command
  digest lives in one process. A journaled approval digest is read, never derived again.

## Consequences

- Journal records hold parts only, so a replay digests commands and events again.
- A consumer cursor taken before this change is stale. The consumer refuses it and the
  reader subscribes from origin. E35 is not shipped (ADR 0121).
- A binary from before this change cannot read a `v2:` digest, so a journal written now is
  not readable by it.
- The domain is a framed string. It stands in for a BLAKE3 `derive_key` context, which
  `lgwks_std` does not offer (gap logicalworks-crates#1176, owner lgwks_std). When it
  lands, the new rule takes a new mark.
- One 256-byte content digest went from p50 541 ns to 597 ns, p95 608 ns to 649 ns
  (oracle, test profile, 1,000 batches of 100).
- Reverse if no stored record with bare hex can still exist: then remove the old rule and
  its mark check.

## Rejected

- Digesting old records again at restore and replacing the stored value: it rewrites
  history, and a `SupersedingResolution` cites the old receipt digest.
- Framing with no version tag: every journaled approval and receipt would fail to match.
- A direct `blake3` dependency for `derive_key`: a second hashing owner beside
  `lgwks_std`.

## Falsifiers

`crates/larry-contracts/tests/sim_digests.rs`
(`sim_two_splits_of_one_text_digest_differently`,
`sim_one_preimage_under_two_kinds_differs`,
`sim_a_record_digested_before_framing_still_decodes_unchanged`,
`sim_a_bound_effect_keeps_the_bytes_it_was_journaled_with`,
`every_kind_is_its_own_domain_and_a_changed_kind_is_a_conflict`),
`crates/larry-runtime/tests/sim_legacy_digests.rs`
(`sim_an_approval_recorded_before_framing_still_releases_its_effect`,
`sim_a_receipt_recorded_before_framing_restores`).
