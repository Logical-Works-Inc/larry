---
type: ADR
title: "ADR 0198: a reply keeps every call it made"
description: "The session conversation holds a reply with all its calls and one answer for each, the Messages request groups the results into one user turn and compaction bounds turns."
resource: /docs/adr/0198-a-reply-keeps-every-call-it-made.md
tags: [larry, adr, executor, model, tools]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#753, larry#511, "https://platform.openai.com/docs/guides/function-calling", "https://docs.anthropic.com/en/api/messages", CWE-770, ADR 0044, ADR 0196]
---

# ADR 0198: a reply keeps every call it made

## Status

Accepted, 2026-11-28 (larry#753, first half of larry#715). It replaces the
exchange bound of ADR 0044 with a turn bound of the same size for one step.

## Context

The conversation held one call and one answer a reply. Running several calls
(larry#715) needs a reply that keeps them all. The Messages API refuses a
`tool_result` that is not in the user turn right after its `tool_use`.

## Decision

1. One exchange is a reply and one answer for each of its calls, in order.
2. A chat request sends the calls in one assistant turn and one `tool` message
   each. A Messages request sends the results in one user turn.
3. Compaction bounds turns: past 240 it folds down to 192, one record line a
   call. For replies of one step these are the 120 and 96 of before.
4. The newest reply's results all stay whole unless nothing else fits.

## Rejected

- One exchange per call: a fold or a clear could split a reply from its
  results, and the gateway refuses an orphan result.
- Raising the client's message bound: it moves the break, it does not remove it.

## Consequences

The session still asks for one call a reply; running several is larry#715.

NOT RUN: a live gateway.

## Reversal

Return to a bound on exchanges if replies of several calls are turned off.

## Proof

`sim_the_results_of_one_reply_ride_in_one_turn`,
`sim_batches_stay_in_the_message_bound_and_the_newest_stays_whole`,
`sim_a_kept_call_counts_its_name_and_arguments`.
