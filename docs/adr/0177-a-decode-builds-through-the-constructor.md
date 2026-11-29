---
type: ADR
title: "ADR 0177: a decode builds through the constructor"
description: Why every contract record with a bound or a digest of its own content is decoded through its constructor.
resource: /docs/adr/0177-a-decode-builds-through-the-constructor.md
tags: [larry, adr, contracts, serde, integrity]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: a_decoded_grant_past_max_depth_is_refused red then green; contracts and runtime tests on the build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#478, larry#475, CWE-502, CWE-345]
---

# 0177: a decode builds through the constructor

Status: accepted, 2026-11-28 (larry#478). PR #718.

## Context

The contract records have private fields, and serde derived `Deserialize` over them. A
decode skipped the constructor. A `Grant` at delegation depth 200 was accepted past the
bound of 3. A `Command`, `Event`, `TerminalReceipt` or `EffectBinding` kept its stored digest,
so `digest()` returned a claim that no code had checked.

## Decision

- `Grant`, `CommandContent`, `Command`, `Event`, `TerminalReceipt` and `EffectBinding` each
  wrap a private `...Fields` struct. That struct is the one list of the members, in memory
  and on the wire.
- Each public type decodes with `serde(try_from)` from its fields into its constructor.
- A stored digest is compared with the derived one. A mismatch is refused and names the
  record, the stored digest and the derived digest.
- The serialized form does not change.
- `EffectBinding::verify_runtime` no longer compares the digest, and
  `BindingField::DisplayDigest` is removed: no binding with a wrong digest can exist.

## Consequences

- A record that was changed in storage fails at its decode, before a reducer or a replay
  sees it.
- This is not authentication. A writer who can change a record can also write the digest
  that matches it. The journal chain and the signed receipt hold that line.
- `AttenuationRequest` stays derived: its constructor refuses nothing, it holds no digest,
  and `attenuate` judges it. `EffectTarget` and `SupersedingResolution` hold digests of
  bytes that are not in the record, so there is nothing to derive them from.
- Causal parents decode to the sorted, deduplicated form the constructor makes.
- `Debug` output of the six types now shows the inner struct.
- Reverse if a stored form needs a digest rule that the current constructor cannot build.
  Give that version its own decode; never skip the check.

## Rejected

- A second wire struct that mirrors each type: two lists of the same members.
- A check at the reducer boundary after the decode: every present and future decode site
  must remember it, and the unchecked value already exists.
- A check on one field (`deserialize_with`): a digest covers several fields.
- `serde(remote = "Self")`: it makes a public decoder that skips the constructor.

## Falsifiers

`crates/larry-contracts/tests/decode_constructors.rs`
(`a_decoded_grant_past_max_depth_is_refused`,
`a_decoded_command_with_a_tampered_digest_is_refused`,
`a_decoded_event_receipt_or_binding_with_a_tampered_digest_is_refused`,
`sim_every_value_a_constructor_refuses_is_refused_on_decode`).
