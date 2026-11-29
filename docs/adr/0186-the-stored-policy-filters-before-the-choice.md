---
type: ADR
title: "ADR 0186: The stored residency policy filters before the choice"
description: Why a tenant's stored country allowlist removes routes before the choice of an unnamed task, and what the refusal names.
resource: /docs/adr/0186-the-stored-policy-filters-before-the-choice.md
tags: [larry, adr, model, residency, routing]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: cargo nextest, method: focused box runs on oracle and toronto, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#743, larry#202, ADR 0117, ADR 0131]
---

# ADR 0186: The stored residency policy filters before the choice

## Context

ADR 0117 checked the stored policy after the choice. A tenant that allowed only
CA, with a US default and a CA route, got a refusal for the default. The CA route
was never tried. In a `rerank` build the best ranked route could be one the
tenant must not use, and the ranker read it.

## Decision

- `model::select::Residency` holds both rules: `LARRY_RESIDENCY` and the stored
  policy. Its one `admits` is the filter, so the ranker never reads a route the
  tenant may not use.
- A named route outside the stored policy is refused by name. It is never
  replaced.
- When no route survives an unnamed choice, the refusal names the default, or
  with no default the environment route, if the stored policy turned it away.
  Otherwise it is `NoEligibleRoute`.
- `LARRY_RESIDENCY` still does not constrain a named route.

Rejected: a second pass in `select_for` that drops the refused winner and chooses
again. It is a second filter, and the ranker still reads the refused route.
Reverse this if a tenant must be told of a refused default and not be served by
another allowed route.

## Consequences

This replaces the known limit in ADR 0117. Without a ranker, ADR 0131 stands:
the eligible default wins, else the eligible environment route. With a default
the policy turns away and two or more allowed routes, there is nothing to choose
between them, so the refusal names the default. A tenant with no default whose
routes are all outside the policy now gets `NoEligibleRoute`.

## Proof

`sim_a_stored_policy_filters_before_the_choice` and
`sim_select_for_matches_the_reference_for_every_seed` failed on the code before
(oracle). `sim_a_best_ranked_route_outside_the_stored_policy_never_reaches_the_ranker`
holds the ranked case over 64 seeds. The shipped binary is driven by
`selection_passes_over_a_default_outside_the_stored_policy` and, with the pinned
ranker, `selection_ranks_only_the_routes_the_stored_policy_allows`.
