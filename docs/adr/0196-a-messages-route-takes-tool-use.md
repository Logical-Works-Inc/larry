---
type: ADR
title: "ADR 0196: a Messages route takes tool use"
description: "A terminal session on an anthropic-messages route offers its steps as tools, takes tool_use blocks back and answers with tool_result blocks through the one reply path."
resource: /docs/adr/0196-a-messages-route-takes-tool-use.md
tags: [larry, adr, executor, model, tools]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#713, larry#511, "https://docs.anthropic.com/en/api/messages", CWE-20, CWE-770, ADR 0185]
---

# ADR 0196: a Messages route takes tool use

## Status

Accepted, 2026-11-28 (larry#713, part 2 of larry#511). It replaces ADR 0185
point 6 for the `anthropic-messages` kind.

## Context

An `openai-chat` route took native tool calls. A Messages route still asked for
one JSON object in text, so a model trained on tool use had to be talked out of
it.

## Decision

1. An `anthropic-messages` route sends the five session tools with
   `input_schema` and `tool_choice: {type: auto, disable_parallel_tool_use:
   true}`.
2. A `tool_use` block parses into the same `Called` and `Reply` as a chat call,
   so approval, executor and receipt keep one path. Text and thinking blocks
   beside it are not echoed back; thinking is never turned on.
3. Only a use that parsed is sent back, as the assistant's `tool_use` block and
   a user `tool_result` block under its id. A refused one is kept as text.
4. `stop_reason` `tool_use` finishes a reply only on a request that offered
   tools. A block with no id, name or input is torn and runs nothing.
5. A blank reply is kept as `(an empty reply)`: the API refuses an empty turn.
6. The JSON fallback of ADR 0185 holds: a refusal naming tools, before any
   exchange, turns the session to the JSON protocol once.

## Rejected

- A dispatcher of its own for Messages: two gates and two executor paths.
- Rewriting a Messages reply into a fake chat document for the chat parser: a
  second, lossy parser that would hide a torn block.

## Consequences

The `openai-responses` kind alone keeps the JSON protocol (larry#714). Every
Messages request carries the five schemas.

NOT RUN: a live Anthropic gateway, and Terminal-Bench (larry#716).

## Reversal

Stop offering tools on the kind if a Terminal-Bench run on one model scores
lower with tool use than with the JSON protocol.

## Proof

`sim_tool_use_replies_seal_the_same_receipt_as_the_openai_calls`,
`sim_a_malformed_tool_use_is_refused_and_runs_nothing`,
`sim_a_cut_tool_use_ends_and_a_refusing_messages_gateway_keeps_json`,
`a_harbor_task_driven_by_tool_use_is_rewarded_and_names_its_protocol`.
