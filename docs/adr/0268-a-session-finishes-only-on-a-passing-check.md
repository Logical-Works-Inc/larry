---
type: ADR
title: "ADR 0268: a session finishes only on a passing check"
description: Why a typed finish step ends a session only when the exact check it names ran last and passed, after a checklist and an identical repeat, and why the report seals verified or unverified.
resource: /docs/adr/0268-a-session-finishes-only-on-a-passing-check.md
tags: [larry, adr, session, verification]
generated: {by: claude-code, at: 2026-12-12}
verified: {by: claude-code, method: the gate sim against a whole-history rule and the session journey on both protocols, red then green, 2026-12-12}
status: accepted
stale_after: 2027-06-12
sources: [larry#559, larry#271, larry#948, ADR 0267, "https://github.com/openai/codex", "https://github.com/sst/opencode", "https://github.com/google-gemini/gemini-cli"]
---

# 0268: a session finishes only on a passing check

Status: accepted, 2026-12-12 (larry#559, part 1 of larry#271), under the Director's order of that
day to work the largest issues and beat Codex and opencode rather than match them.

## Context

A session ended when the model said `done`, so a claim of success was worth what the model said
it was. In larry#271's evidence, a prompt that asks the model to verify moves a benchmark by
-2.3 pp and a tool that enforces it by +3.3 pp. Read 2026-12-12: Codex, opencode and gemini-cli
end a turn when the model stops calling tools and check nothing; none records whether the work
was verified.

## Decision

- A typed `finish {summary, check, artifacts?}` step, offered on every protocol beside `done`.
  `check` is the exact command whose passing run proves the work; `artifacts` are at most 32
  repo-relative paths the task asks for.
- It is judged in code, never in the prompt, and in this order: a command has run; the last
  command is exactly `check`; it exited 0 (not timed out, not interrupted, not a signal); no edit
  or patch ran after it; every artifact is a regular file in the folder, opened without following
  a link. A refusal names the first condition that failed and what to do.
- When all hold, the answer is a checklist: outputs where the task asks, no needed server stopped,
  nothing temporary left. Only the identical `finish` again, with no command, edit or patch
  between, ends the session; the conditions are judged again on the repeat. There is no override.
- An edit or patch counts as a change unless its record is that step's own refusal, which wrote
  nothing: the gate fails closed, so the worst case is one more run of the check.
- The sealed report's `session.verification` is `{verified: true, check, step}` after an accepted
  `finish`, else `{verified: false}`; `changes` keeps each finish's verdict. `done` still ends at
  once and is sealed unverified, so every journey keeps working.

## Consequences

- A report says whether its session proved its work and with which command. A model that edits
  after its check, or names a check it never ran, cannot end verified.
- A session that verifies spends two more model turns: the check and the confirming repeat.

## Rejected

- Asking the model to verify in the prompt: the cited ablation measured it as a loss.
- An override token in the summary: any text the model writes would lift the gate.
- Checking servers and retained state in code: no portable, confined process table; they are on
  the checklist the model confirms instead (larry#271 part 2 may add probes).
- Accepting any passing command since the last change: the model could pass a weaker command.
