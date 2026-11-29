---
type: ADR
title: "ADR 0212: Larry's effect intent is written only by its constructor"
description: Why EffectIntent wraps one private field struct with read accessors, instead of private fields on a derived decode.
resource: /docs/adr/0212-an-effect-intent-is-written-only-by-its-constructor.md
tags: [larry, adr, contracts, security]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: focused tests and clippy on the oracle box and the CI run of PR 798, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#483, larry#475, "CWE-471", "CWE-639"]
---

# 0212: An effect intent is written only by its constructor

## Status

Accepted, 2026-11-29 (larry#483, part of larry#475).

## Context

`EffectIntent` is the record written before an effect is dispatched. It names the tenant, the run and the
authority generation of a reservation. Its fields were public, so any holder of the value could write another
tenant or another generation into an intent after it was built.

## Decision

- `EffectIntent` wraps one private struct, `EffectIntentFields`. A holder reads each field through an
  accessor and writes none.
- `EffectIntent::new` and `with_binding` are the only ways to build one.
- A decode builds the intent through `EffectIntent::new`. The stored member names do not change.
- Two examples on the type are the proof: a read compiles and a write of the tenant does not.
  `sim_sealed_intent` runs both, because no lane runs documentation tests.

## Rejected

- Private fields on `EffectIntent` itself with a derived decode. The decode then skips the constructor.
- The compile-fail example alone. No lane runs it, so nothing holds the rule.
- `trybuild`. It is a new dependency for one assertion.

## Consequences

- A test that must forge a journaled intent builds a new one through the constructor, as
  `sim_forged_restore` does.
- `sim_sealed_intent` starts a second `cargo test --doc` inside the suite.

## Reversal

Reverse the test that starts `cargo` when a CI lane runs the documentation tests of `larry-contracts`.
Reverse the wrapper when a stored intent of an older build no longer decodes to the same value.
