---
type: ADR
title: "ADR 0171: the grant is judged at the effect boundary"
description: "Larry journals the grant and presenter of a displayed effect and judges them against the current policy before every mutating reach."
resource: /docs/adr/0171-the-grant-is-judged-at-the-effect-boundary.md
tags: [larry, adr, runtime, authority]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#477, larry#475, larry#418, /docs/adr/0017-retry-on-lgwks-bot.md]
---

## Status

Accepted. Number 0171: `main` holds 0170 (larry#510), and open pull requests
name no later one.

## Context

The authority equation of Cell 04 (D07) says a child grant is the parent's
grants cut by the resource policy, the budget and the expiry, and is validated
again at the effect boundary. `attenuate` had test callers only and
`validate_at_effect_boundary` had none. The latter took a cost as a bare
number and no holder or tenant, so a token ceiling could cover a money cost and
any worker could present any grant. On `main` a worker could submit another
worker's displayed effect and have it sent, and a restart under a narrowed
policy of the same revision sent an open effect again.

## Decision

Wire the check. `Grant::covers` is the one judgement of a grant against an
`EffectClaim`: tenant, holder, expiry, scopes, unit and budget. Display
selects with it, admission re-checks it against the authenticated principal,
and `Runtime::check_boundary` runs `validate_at_effect_boundary` (covers, then
the current resource policy) before every mutating reach. The grant and the
presenting worker are journaled beside the intent, so a restored effect is
judged on its record. A bound effect with no recorded grant is not sent. The
executor derives its worker's grant with `attenuate`.

## Consequences

A journal written before this change holds no grant, so a bound effect it left
open is never sent again and stays visibly unresolved. A boundary refusal
records no outcome, so a restart under a policy that allows the effect again
sends it. One intent record grows from 1,452 to 1,762 bytes in the seeded
fixture. An effect with no displayed target was admitted under no grant and is
not judged here.

Not proven: no live Secure-Authority supplies or revokes the grant (larry#418),
and no binary journey drives a refusal, because every shipped door presents the
grant it derived for its own worker.

Rejected: delete the check and name `lgwks_bot::gate` its owner. That gate
compares capability names only, with no holder, tenant or unit.
Rejected: keep the grant in memory only, which leaves every restart unchecked.
Rejected: put the grant on `EffectIntent`, which ends its `Copy` and changes a
public record every caller holds.

larry#418 moving grants onto Secure-Authority, with a check that carries the
holder and a typed cost, reverses where the judgement lives.
