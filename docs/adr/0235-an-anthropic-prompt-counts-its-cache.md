---
type: ADR
title: "ADR 0235: an Anthropic prompt counts its cache"
description: Why an Anthropic reply's prompt is its input tokens plus both cache counts.
resource: /docs/adr/0235-an-anthropic-prompt-counts-its-cache.md
tags: [larry, adr, model, budget]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the adapter sim red then green; 1144 lib, provider, budget and eval tests on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#853, larry#508, larry#204, "https://docs.claude.com/en/docs/build-with-claude/prompt-caching"]
---

# 0235: an Anthropic prompt counts its cache

Status: accepted, 2026-11-29 (larry#853).

## Context

Anthropic's `input_tokens` counts only the tokens neither read from nor written to the cache. Larry
took it as the whole prompt and dropped cache counts larger than it, so the tenant budget and the
eval cost settled on the uncached count alone.

## Decision

- An Anthropic reply's prompt is `input_tokens` plus `cache_read_input_tokens` plus
  `cache_creation_input_tokens`, an absent cache count adding nothing.
- A sum that does not fit is no usage report, so the budget settles at the reservation.
- Chat and Responses replies are unchanged: their totals already include cached tokens.

## Consequences

- MEASURED: seed 0 of the adapter sim counted a prompt of 26 for a reply of 3,042 before.
- A gateway that serves the Messages shape with an inclusive `input_tokens` is now counted high,
  never low.
- Larry may send `cache_control` (larry#508) without the budget losing the cached tokens.
- Reverse when Anthropic reports a prompt total that includes the cache.

## Rejected

- Adding the cache counts in the shared counter: it would count chat and Responses caches twice.

## Falsifiers

- `model::wire::adapter::sim_each_new_kind_reads_its_reply_to_one_shape`.
