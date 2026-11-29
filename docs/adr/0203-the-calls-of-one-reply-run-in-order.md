---
type: ADR
title: "ADR 0203: the calls of one reply run in order"
description: "A session reply with up to 16 calls runs them one at a time through the single step path, each behind its own approval, and answers every call id."
resource: /docs/adr/0203-the-calls-of-one-reply-run-in-order.md
tags: [larry, adr, executor, model, tools]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#715, larry#511, "https://platform.openai.com/docs/guides/function-calling", "https://docs.anthropic.com/en/api/messages", CWE-20, CWE-770, ADR 0185, ADR 0196, ADR 0211]
---

# ADR 0203: the calls of one reply run in order

## Status

Accepted, 2026-11-29 (larry#715). It replaces the one call a reply of ADR 0185
and ADR 0196.

## Context

A parallel-capable model calls several tools in one reply. Larry asked for one
and refused a reply with more, so each such reply cost a turn and ran nothing.

## Decision

1. A reply may make 2 to 16 calls. The request no longer asks for one.
2. The calls run in the reply's order, one at a time, through the same step
   path as a single call: its own approval, record and receipt.
3. Every call id is answered in order. A call the parser refuses runs nothing,
   is answered with its reason and is kept with the arguments `{}`.
4. A `done` behind a declined or refused call is not taken: the model reads
   that result first. A `done` that is taken ends the batch there.
5. A cancel, a halt or the 256 step bound ends the batch. No later call runs.
6. A reply runs nothing and is refused whole when it makes more than 16 calls,
   or its calls do not each have a distinct id and a tool name of letters,
   digits, `_` and `-`.
7. A reply that takes no step counts toward the three refusals: one none of
   whose calls can be read, or a batch of refused calls and the `done` calls they
   hold back, with a refused call first (larry#824). Such a batch once reset the
   count, so a model that repeated it was asked again with no bound (CWE-835).

## Rejected

- Running calls at the same time: an approval is a question to one person, and
  an edit behind a command depends on what the command wrote.
- Refusing the whole batch for one bad call: the good calls are paid for and a
  decline or a bad member would then cost every result.
- Taking `done` after a declined call: the model has not seen that its work did
  not happen.

## Consequences

The Responses route still speaks JSON, one step a reply (larry#714).

NOT RUN: a live gateway.

## Reversal

Ask the gateway for one call again (`parallel_tool_calls` false,
`disable_parallel_tool_use` true) if batches lower the Terminal-Bench pass rate.

## Proof

`sim_a_batch_with_a_decline_and_a_refused_member_answers_each_call`,
`sim_a_cancel_mid_batch_runs_nothing_after_it`,
`sim_a_done_in_a_batch_ends_only_after_calls_that_ran`,
`sim_a_batch_that_cannot_be_answered_runs_nothing`,
`sim_the_step_bound_ends_a_batch_part_way`,
`sim_a_batch_that_takes_no_step_counts_toward_the_refused_bound`, and the two
tool journeys of `tests/support/acp_tools.rs`.
