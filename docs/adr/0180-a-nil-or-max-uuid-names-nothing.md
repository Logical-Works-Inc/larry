---
type: ADR
title: "ADR 0180: a nil or max UUID names nothing"
description: "No Larry identifier holds the nil or max UUID: the id type refuses both typed at every door, and a tenant name that spells one is refused before any state changes."
resource: /docs/adr/0180-a-nil-or-max-uuid-names-nothing.md
tags: [larry, adr, identity, tenant]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#480, larry#475, INVARIANTS.md]
---

## Status

Accepted.

## Context

`TenantId`, `RunId` and the other identifiers took the nil and the max UUID
(RFC 9562 sections 5.9 and 5.10). A nil tenant is a shared default identity that
two callers can both name. `larry serve key 00000000-0000-0000-0000-000000000000`
exited 0 and minted a key.

## Decision

One private check in `larry_contracts::ids` refuses both values with
`IdError::Nil` or `IdError::Max`. `from_bytes` (now fallible), `FromStr`,
`Deserialize` and `generate` pass through it. The rule holds for all seven UUID
identifier types.

A tenant is also named by text: `LARRY_TENANT`, `larry serve key` and the key a
served request presents. Each asks the id type whether the name spells a reserved
UUID. `LARRY_TENANT` is judged before the store opens. `larry serve revoke` still
takes such a name, so a key minted before this change can be removed.

## Rejected

- Require UUID version 7. The stored default tenant is 16 random bytes; named
  tenants, workers and operation ids are BLAKE3 bytes; a keyed run id is derived
  from its hash. Every existing state directory would be refused, and its keys
  and receipts orphaned.
- Check at each door. A new door would start without the rule.

## Consequences

- A journal or payload that records a nil or max identifier now fails to decode,
  so `restore` refuses it. Before, the tick refused the one effect and went on.
  The same holds for the grant and holder a displayed effect records (larry#477).
- The all-zero refusals in `fence::effect_key` and `revoke` can no longer be
  reached with a typed identifier. They stay as the integer conversion requires.
- Larry has no `--tenant` flag; the name doors above are the command line.

## Reverse when

A count over real state directories shows every stored tenant and run id is
version 7. Then the check can require version 7.
