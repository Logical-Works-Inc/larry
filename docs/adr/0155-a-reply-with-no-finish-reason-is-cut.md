---
type: ADR
title: "ADR 0155: a reply with no finish_reason is a cut reply"
description: Why Larry refuses a chat reply whose finish_reason is missing or null as Unfinished absent, whatever its usage says, and sends it once.
resource: /docs/adr/0155-a-reply-with-no-finish-reason-is-cut.md
tags: [larry, adr, model, wire]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: a_reply_with_no_finish_reason_on_a_strict_route_is_unfinished red then green; 357 focused tests on Oracle, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#513, larry#475, larry#396, OpenAI chat completion object finish_reason]
---

# 0155: a reply with no finish_reason is a cut reply

Status: accepted, 2026-11-28 (larry#513). Supersedes the missing-or-null clause of ADR 0096.

## Context

ADR 0096 read a missing or `null` `finish_reason` as finished, because many gateways send
none. A gateway that cut a reply and said nothing then had half a file written, accepted
and sealed. The OpenAI chat completion object requires the member on every finished choice.

## Decision

- A missing or `null` `finish_reason` is `ModelError::Unfinished` with the reason
  `absent`, in a bare document and in a stream whose chunks never name one.
- `usage` changes nothing: it counts tokens and does not say the model stopped.
- `client::is_retryable` stays the one retry owner. `Unfinished` is terminal there.
- The Messages and Responses readers already refuse a missing `stop_reason` or `status`.

Rejected: accepting an absent reason when `usage` shows tokens left under a cap. The chat
request sends no `max_tokens`, so there is no cap to compare with. Rejected: a list of
route kinds allowed to omit the member. No served kind is documented to omit it.
Rejected: the check in the executor's file author only. Sessions and `larry model` would
still read a cut reply as whole.

## Consequences

- A gateway that sends no reason on a whole reply is refused: one paid call, nothing
  written. Reverse this for a named route if its sealed refusals show `absent` for
  replies that were whole.
- Falsifiers: `model::wire::sim` (`a_reply_with_no_finish_reason_on_a_strict_route_is_unfinished`),
  `tests/model_cli_journey.rs` (`a_cut_reply_fails_naming_its_reason_and_an_empty_one_prints_nothing`),
  `tests/mcp_stdio_journey.rs` (`a_rejected_or_refused_task_is_a_failed_tool_result_never_success`).
