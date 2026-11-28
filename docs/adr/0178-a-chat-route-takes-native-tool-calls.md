---
type: ADR
title: "ADR 0178: a chat route takes native tool calls"
description: "A terminal session on an openai-chat route offers its steps as function tools, runs each call through the one reply path and names the protocol in the report."
resource: /docs/adr/0178-a-chat-route-takes-native-tool-calls.md
tags: [larry, adr, executor, model, tools]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#712, larry#511, CWE-20, CWE-770, INVARIANTS.md]
---

# ADR 0178: a chat route takes native tool calls

## Status

Accepted, 2026-11-28 (larry#712, part 1 of larry#511).

## Context

A terminal session asked every model for one JSON object in its text. A model
trained on function tools calls them, its `tool_calls` reply carries no
content, and the session ended as a refusal with nothing run.

## Decision

1. A route of kind `openai-chat` sends `tools` with `shell`, `read`, `edit`,
   `apply_patch` and `done`, and `parallel_tool_calls: false`.
2. A call parses into the same `Reply` as the JSON object, through one
   function, so approval, executor and receipt have one path. Only a call that
   parsed is echoed as a call, answered by a `tool` turn under its id. A
   refused one is kept as text, so no request carries a call with no result.
3. A text reply is still read as the JSON object, for a gateway that drops
   `tools` unread.
4. A 400, 404 or 422 whose reason says `tool`, before any exchange, turns the
   session to the JSON protocol once.
5. The report's `session.protocol` is `tools` or `json`.
6. More than one call in a reply runs none of them (larry#715). The other two
   kinds keep the JSON protocol (larry#713, larry#714). A call keeps the 8 KiB
   reply bound (larry#716).

## Rejected

- A second dispatcher for calls: two approval paths to keep equal.
- A route setting that turns tools on: a first-timer's route stays broken.
- Echoing every call with a made-up result for a refused one: the model reads
  a result for work that never ran.

## Consequences

A model that calls tools now finishes a task on a chat route. Every request on
that route carries the five schemas.

MEASURED on the Oracle box: the first request is 2,495 bytes with tools and
1,241 in the JSON protocol, a prefix a provider can cache. Through `larry acp`
on the seeded gateway, 16 runs: p50 202 ms and p95 274 ms for four model calls.
NOT RUN: a live model, and Terminal-Bench before and after (larry#716).

## Reversal

Remove the offer if a Terminal-Bench run on one model scores lower with tools
than with the JSON protocol.

## Proof

`sim_native_tool_calls_seal_the_same_receipt_as_the_json_path`,
`sim_a_malformed_tool_call_is_refused_and_runs_nothing`,
`sim_a_gateway_that_refuses_tools_keeps_the_json_protocol`,
`sim_a_streamed_tool_call_is_gathered_and_bounded`,
`a_harbor_task_driven_by_tool_calls_is_rewarded_and_names_its_protocol`.
