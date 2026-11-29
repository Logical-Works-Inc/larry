---
type: ADR
title: "ADR 0175: an effect names at least one scope"
description: "Larry refuses an effect with no scope at construction, decode and admission, and never reads a capability deficit as covered."
resource: /docs/adr/0175-an-effect-names-at-least-one-scope.md
tags: [larry, adr, runtime, authority]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#476, larry#475, /docs/adr/0018-gate-on-lgwks-bot-grants.md]
---

## Status

Accepted. Number 0175: `main` holds 0174 and open pull requests name up to 0174.

## Context

The reducer of D36 judges coverage scope by scope. An effect that named no
scope therefore passed the policy check and the capability check, and was
authorized. `first_uncovered` also answered "covered" for a capability deficit
that named no required scope (CWE-862, CWE-636).

## Decision

`EffectRequest::new` returns `AuthorityError::NoScope` for an empty scope set,
and the decode holds the same rule. `submit_protocol` refuses a scope-less
`Submit` before any write. A scope-less command from the ready queue, or one a
restore holds pending, is refused before its run is tracked, and the journal
records `CommandRefusal::NoScope`. A deficit that names no required scope
denies the first required scope.

## Consequences

A journal that holds a reservation with no scope no longer restores: it is
refused with the codec cause. No shipped door writes one, because the executor
requires `file.read` and `process.spawn` for every task. `EffectRequest::new`
is no longer `const`, and each caller handles the refusal.

Not proven: no binary journey drives the refusal, because no shipped door can
produce an empty scope set.

Rejected: deny an empty set only inside `decide`. The effect would still be
built, journaled and decoded, and its run would move before the refusal.
Rejected: ask a scope of mutating effects only. `EffectRequest` does not say
whether an effect mutates, and an effect that reads also needs a grant.

An effect kind that needs no authority at all reverses this.
