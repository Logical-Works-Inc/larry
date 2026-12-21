---
type: Codebook
title: Larry codebook, contracts
description: The contracts part of CODEBOOK.md.
resource: /docs/codebook/contracts.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: none
reviewed: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: contracts

## crates/larry-contracts (pure algebra; no tenant state, clock, entropy or I/O; one process cache of at most 64 immutable grant sets derived from scope bits)

| Module | Owns |
|---|---|
| `ids` | Typed identifiers, none holding the nil or max UUID (larry#480, ADR 0183), and BLAKE3 content digests: `ContentDigest::of` frames the kind's domain and each part and is written `v2:`; bare hex is an older digest, checked by the rule that wrote it (larry#479, ADR 0187). Both decode from the text the format lends, with no copy (larry#482) |
| `state` | The run-state algebra and its one transition function |
| `event` | Recorded events and per-run sequencing |
| `command` | Command envelopes and duplicate suppression |
| `effect` | Intents, reconciliation strategies, terminal receipts; an `EffectIntent` is read through accessors and written only by its constructor, a decode included (larry#483, ADR 0218) |
| `authority` | Grants, attenuation (the executor's worker grant), the one cover rule for a typed claim and the boundary re-validation |
| `binding` | Resolution of an intent to its external target; five identity fields of at most 65,536 bytes and the payload `PayloadHasher` streams, at most 256 MiB (larry#481) |
| `replay` | The pure authorization reducer and pinned replay; expiry on `lgwks_runtime::skew::lease_holds`, coverage on `lgwks_runtime::gate::GrantSet` (larry#77); no effect without a scope is built or decoded, and a deficit naming no required scope still refuses (larry#476); coverage is asked one scope at a time of the grant set kept for each distinct scope set, 64 at most (larry#482) |
| `error`, `decode` (private) | Every typed contract failure; `decode` the refusal of a stored record its constructor would not build: `Grant`, `Command`, `CommandContent`, `Event`, `TerminalReceipt` and `EffectBinding` each decode their one field list and pass it to that constructor, a stored digest derived again (larry#478) |
| `workspace` | The pure workspace projection types and the owner boundary: `WorkBoard`, `WorkItem`, `WorkVersion`, the Continue request, receipt and outcome, `MooWorkspaceAdapter` and the absent-owner `MissingMooAdapter`. The stateful coordinator is `runtime::workspace` (larry#484, ADR 0258) |
| `fixture` (test only) | Pinned instants shared by the unit tests |
