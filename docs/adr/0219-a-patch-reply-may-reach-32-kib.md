---
type: ADR
title: "ADR 0219: A patch reply may reach 32 KiB"
description: Why an apply_patch reply has its own 32 KiB bound while every other session step keeps 8 KiB.
resource: /docs/adr/0219-a-patch-reply-may-reach-32-kib.md
tags: [larry, adr, session, bounds]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: a journey of the shipped larry acp writing 20,480 bytes in one patch, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#716, larry#511, ADR 0044, ADR 0185, CWE-770, "Anthropic Messages API max_tokens"]
---

# 0219: A patch reply may reach 32 KiB

## Status

Accepted, 2026-11-29 (larry#716, part of larry#511).

## Context

A session refused any reply over 8,192 bytes. A file of 20,480 bytes written by one `apply_patch` is a reply
of about 23,000 bytes, so the session could not write it. The other steps need no more room: a command,
summary, path or edit field is held to 4,096 bytes.

## Decision

A reply that says a patch may be 32,768 bytes. That covers the arguments of an `apply_patch` call and the
whole `{"patch": …}` object. Every other reply keeps 8,192 bytes. Past 32,768 bytes the model is told the
patch bound, so it can split the file.

A patch the session takes is kept whole in the conversation, as a call or as text, so the next request
shows the model what it changed. A refused reply is still kept only up to 8,192 bytes.

The report is unchanged: its record of a patch holds each file's digests and never the patch text, and its
diff keeps the 1 MiB bound. Compaction is unchanged: the newest step is never folded, an older patch folds
into one line, and a window too small for the newest step ends the session as a typed refusal (ADR 0044).

## Rejected

- One higher bound for every step. The fields inside the other steps stay at 4,096 bytes, so the room would
  only grow what a broken reply adds to the next request.
- 65,536 bytes. A Messages request carries `max_tokens` 8,192, about 32,768 bytes of text, so a longer
  patch is cut by the gateway and refused as unfinished.
- No patch text in the conversation, only its length. The model could not see what it changed without a
  paid read of the file.

## Consequences

- One reply can add 32,768 bytes to the conversation where it added at most 8,192 before.
- A person is asked to approve the whole patch text before anything is written, as before.
- The Terminal-Bench pass rate before and after this part is NOT RUN. Scored runs spend model money, which
  larry#72 leaves to the Director; larry#95 holds the scored runs.

## Reversal

Reverse this when a route's output limit is read from the route, and let that limit set the patch bound.
