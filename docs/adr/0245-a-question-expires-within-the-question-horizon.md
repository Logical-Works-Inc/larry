---
type: ADR
title: "ADR 0245: A question expires within the question horizon"
description: Why an Ask that expires too far ahead is refused, where the bound lives and why restore does not judge it.
resource: /docs/adr/0245-a-question-expires-within-the-question-horizon.md
tags: [larry, adr, runtime, approval, bounds]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: e30_a_question_past_the_horizon_is_refused_and_nothing_is_written red then green on Oracle, 2026-12-02}
status: accepted
stale_after: 2027-06-02
sources: [larry#867, larry#333, ADR 0027, "CWE-770: Allocation of Resources Without Limits or Throttling"]
---

# 0245: A question expires within the question horizon

Status: accepted, 2026-12-02 (larry#867).

## Context

`check_ask` bounded how many questions are pending (256, with a tenant share) but not how far
ahead one expires. A tenant could ask questions that expire in a hundred years and hold its
whole share of the pending set until a retirement, so its later questions were refused.

## Decision

- `RuntimeSettings::question_horizon`: 7 days unless set; `validate` refuses zero or past 30
  days as `BadSetting` named `question_horizon_secs`.
- `check_ask` refuses an `Ask` whose `expires_at` is past `at + horizon` as
  `QuestionError::ExpiresPastHorizon`, before the pending bounds. Nothing is written or held.
- `restore` never runs `check_ask`, so a journal recorded before replays unchanged.

## Consequences

- No question holds a slot longer than the horizon. A host that needs longer sets it, up to
  30 days.

## Rejected

- Clamping the expiry to the horizon: it silently changes what the requester asked, and the
  recorded question bytes would no longer say when it expires. Reversed if a client protocol
  ever asks for "as long as allowed" as its own value.
