---
type: Invariants
title: Larry invariants, Contracts (crates/larry-contracts)
description: The Contracts (crates/larry-contracts) rules of INVARIANTS.md, one rule per line.
resource: /docs/invariants/04-contracts.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: rules moved from INVARIANTS.md word for word, larry#871}
status: public-alpha
stale_after: 2026-12-16
sources: [/INVARIANTS.md, larry#871]
---

# Larry invariants: Contracts (crates/larry-contracts)

- `larry-contracts` owns no state, reads no clock and performs no I/O. Why: the algebra must stay pure to be replayable. Test: `crates/larry-contracts/tests/construction.rs`.
  - A record its constructor can refuse, or that holds a digest of its own content, is decoded only through that constructor (`serde(try_from)` over its one field struct), and a stored digest that is not the derived one is refused. Why: a derived decode accepted delegation depth 200 and kept any stored digest (larry#478, ADR 0177, CWE-502, CWE-345).
  - Test: `crates/larry-contracts/tests/decode_constructors.rs` (`a_decoded_grant_past_max_depth_is_refused`, `a_decoded_command_with_a_tampered_digest_is_refused`, `a_decoded_event_receipt_or_binding_with_a_tampered_digest_is_refused`, `sim_every_value_a_constructor_refuses_is_refused_on_decode`).
  - An effect's payload is bound by the digest `PayloadHasher` streams from its owner, at most 268,435,456 bytes, over the same domain bytes as before; the other five identity fields keep 65,536. Why: a file write, an attachment or a task document past 64 KiB could not be bound, so it could not run (larry#481, ADR 0190).
  - Test: `crates/larry-runtime/tests/sim_large_payload.rs` (`a_ten_mib_payload_binds_and_one_changed_byte_is_payload_changed`), `crates/larry-contracts/tests/sim_payload_digest.rs`, `tests/acp_harbor_journey.rs` (`a_session_whose_document_passes_the_field_bound_runs`). Every content digest frames the domain of its kind and then each part behind its length,
  - and is written `v2:`; a bare-hex digest is one from before and is derived and compared the old way, never rewritten, so an old record decodes unchanged and an old approval still names its effect; the e65 field, resolved and display digests keep their self-tagged bytes, so a journaled bound intent keeps its effect key.
  - Why: unframed parts gave two splits one digest and untagged kinds shared one preimage (larry#479, ADR 0187, CWE-345). Test: `crates/larry-contracts/tests/sim_digests.rs` (`sim_two_splits_of_one_text_digest_differently`, `sim_one_preimage_under_two_kinds_differs`, `sim_a_record_digested_before_framing_still_decodes_unchanged`,
  - `sim_a_bound_effect_keeps_the_bytes_it_was_journaled_with`, `every_kind_is_its_own_domain_and_a_changed_kind_is_a_conflict`), `crates/larry-runtime/tests/sim_legacy_digests.rs`. An `EffectIntent` is read through accessors and written only by its constructor, a decode included, with the same stored member names.
  - Why: a holder of a built intent could write another tenant or authority generation into it (larry#483, ADR 0218, CWE-471, CWE-639). Test: `crates/larry-contracts/tests/sim_sealed_intent.rs` (`a_holder_cannot_re_tenant_an_intent`, `sim_an_intent_keeps_what_it_was_reserved_with`).
  - When the 256 Continue retry slots are taken, a new command takes one the workspace owner certainly did not admit (disconnected or refused); an identity queued, of unknown outcome or answered by a mismatched receipt is never evicted. Why: 256 refused Continues blocked every later one (larry#846, ADR 0233, E28).
  - Test: `crates/larry-contracts/tests/workspace.rs` (`sim_a_history_of_continues_never_admitted_still_queues_a_valid_one`, `sim_an_identity_the_owner_may_hold_is_never_given_up`, `a_later_answer_never_frees_an_identity_the_owner_may_hold`).
