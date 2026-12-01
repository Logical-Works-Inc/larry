---
type: ADR
title: "ADR 0238: Responses routes call tools"
description: Why a session on an OpenAI Responses route offers its steps as function tools.
resource: /docs/adr/0238-responses-routes-call-tools.md
tags: [larry, adr, model, session]
generated: {by: claude-code, at: 2026-12-01}
verified: {by: claude-code, method: the Responses session sims red then green with the chat and Messages twins, 2026-12-01}
status: accepted
stale_after: 2027-06-01
sources: [larry#714, larry#511, ADR 0185, ADR 0196, ADR 0203, "https://platform.openai.com/docs/api-reference/responses"]
---

# 0238: Responses routes call tools

Status: accepted, 2026-12-01 (larry#714).

## Context

Chat and Messages routes offered a session its steps as tools (ADR 0185, ADR 0196). A Responses
route kept the JSON protocol, so a bad reply cost a turn and one reply could take one step only.

## Decision

- A Responses request offers each step as a flat `function` tool: `type`, `name`, `description`
  and `parameters`.
- A model call rides in `input` as its own `function_call` item. Its result is a
  `function_call_output` item under the same `call_id`.
- A reply's `function_call` output items are its calls, read into the same reply enum. The bound
  of 16 calls holds, and a member with no call id, name or arguments text tears the reply.
- A reply runs only at `status` `completed`. A refused tools request still turns the session to
  the JSON protocol once.

## Consequences

- One seed seals one report on all three kinds.
- A reasoning item and a message item beside a call are kept out of the steps.

## Rejected

- Keeping the JSON protocol on Responses: a reply the model writes by hand fails more often
  than a native call, and the route could not take several steps in one reply.

## Falsifiers

- `executor::session::sim_run::tools::responses::sim_responses_function_calls_seal_the_same_receipt_as_the_openai_calls`.
- `executor::session::sim_run::tools::responses::sim_a_torn_function_call_runs_nothing_and_an_incomplete_reply_refuses`.
