---
type: ADR
title: "ADR 0212: a Responses call goes back with its reasoning"
description: "An openai-responses session offers flat tools with store false and returns each function_call with the output items it came with, bounded per call."
resource: /docs/adr/0212-a-responses-call-goes-back-with-its-reasoning.md
tags: [larry, adr, executor, model, tools]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#714, larry#511, "https://developers.openai.com/api/docs/guides/function-calling", "https://developers.openai.com/api/docs/guides/reasoning", CWE-20, CWE-770, ADR 0119, ADR 0185, ADR 0196, ADR 0203]
---

# ADR 0212: a Responses call goes back with its reasoning

## Status

Accepted, 2026-11-29 (larry#714). With ADR 0185 and ADR 0196, every route kind
now speaks tools.

## Context

An `openai-responses` route kept the JSON protocol. The API calls a tool with a
`function_call` item, takes the result as a `function_call_output` item, and
asks that a reasoning model's reasoning items go back with its calls.

## Decision

1. The tools go as flat functions with `strict` false, so the schemas are the
   ones the other shapes send.
2. A tool request sets `store` false. The gateway keeps no response, and the
   reasoning comes back sealed in the item.
3. Each call keeps the output items since the call before it, then its own item
   without the arguments. The next request sends them as they came and puts in
   the arguments the history holds.
4. Past 65,536 bytes of items a call goes back bare, with no item id.
5. The items count toward the session window like the rest of the turn.
6. A `function_call` item without a `call_id`, a name or arguments text tears
   the reply, as on the other shapes. A gateway that refuses tools keeps the
   JSON protocol.

## Rejected

- Rebuilding bare items only: a reasoning model would lose the reasoning the
  API asks to see again.
- `store` true with `previous_response_id`: the provider would keep the
  session, and compaction could not drop a turn.

## Consequences

A history can carry up to 64 KiB of sealed reasoning a call, which compaction
sees. A plain request, with no tools, is unchanged.

NOT RUN: a live gateway.

## Reversal

Send bare items if a live gateway refuses replayed items with `store` false, or
if their bytes push sessions into compaction early on Terminal-Bench.

## Proof

`sim_responses_function_calls_seal_the_same_receipt_as_the_json_path`,
`sim_a_torn_or_oversized_responses_item_stays_bounded`,
`sim_a_responses_gateway_that_refuses_tools_keeps_the_json_protocol`, the batch
sims of `sim_session_batch.rs` and
`a_harbor_task_driven_by_function_calls_is_rewarded_and_names_its_protocol`.
