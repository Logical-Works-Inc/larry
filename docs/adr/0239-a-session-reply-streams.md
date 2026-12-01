---
type: ADR
title: "ADR 0239: a session reply streams"
description: Why a terminal session asks every kind to stream, and names each provider's prompt-cache hints.
resource: /docs/adr/0239-a-session-reply-streams.md
tags: [larry, adr, model, session]
generated: {by: claude-code, at: 2026-12-01}
verified: {by: claude-code, method: the streamed session sims and the assembler sims red then green, 2026-12-01}
status: accepted
stale_after: 2027-06-01
sources: [larry#508, larry#475, logicalworks-crates#1174, ADR 0157, ADR 0172, ADR 0235, "https://platform.openai.com/docs/api-reference/responses-streaming", "https://docs.claude.com/en/docs/build-with-claude/streaming", "https://docs.claude.com/en/docs/build-with-claude/prompt-caching", "https://html.spec.whatwg.org/multipage/server-sent-events.html"]
---

# 0239: a session reply streams

Status: accepted, 2026-12-01 (larry#508).

## Context

Every session request waited for the whole reply, so the person saw nothing while the model
wrote. No request named a prompt-cache hint, so each of 30 turns could pay for its whole
prefix again. The connection pool landed first (ADR 0172).

## Decision

- A session request carries `stream: true`. A chat request also asks for its usage
  (`stream_options.include_usage`).
- OpenAI chat and Responses requests name `prompt_cache_key`: 32 hex characters of BLAKE3 over
  the tenant and route, so two tenants never share a cache.
- A Messages request marks three breakpoints: the system block, the last tool and the last
  block of the newest turn.
- The exchange thread posts with `lgwks_std::http::Client::post_stream_with` (#1174). It hands
  each event to the caller through a channel of 64, so a slow caller costs time, not memory.
- The caller polls the cancel between events and every 25 ms.
- `model::stream::Gather` turns the events into the text the model writes and into the reply
  document. The kind's parser in `model::wire` still judges finish, usage and calls.
- The text reaches `Observer::drafted` with keys masked. ACP sends it as `agent_thought_chunk`.
  The terminal shows its newest line in the status row and drops a piece when the frame is full.
- A 2xx that is no `text/event-stream` is read whole as before. A stream's own `error` event is
  a 502. A stream past 4 MiB, out of order, or with a delta missing its text is refused typed.

## Consequences

- One seed seals one report whether its replies arrive whole or streamed, on all three kinds.
- A draft is never a step: a torn stream runs nothing.
- MEASURED before and after: see the PR for the 30-turn first-token and per-turn numbers.

## Rejected

- Parsing each stream straight into a completion: a second parser would judge finish, usage
  and calls beside `model::wire`, and the two would drift.
- Buffering the SSE body and parsing it at the end: the person would still see nothing until
  the reply ends, which is the defect.

## Falsifiers

- `executor::session::sim_run::tools::stream` (`sim_a_streamed_reply_seals_the_same_receipt_and_is_heard_first`,
  `sim_the_first_line_is_heard_before_the_reply_ends`,
  `sim_a_torn_or_unfinished_stream_runs_nothing_and_a_cancel_ends_it`).
- `model::stream::sim` (`sim_each_kind_gathers_to_the_document_its_parser_reads`,
  `sim_every_broken_stream_is_refused_typed`, `sim_a_streamed_body_names_its_cache_hints`).
