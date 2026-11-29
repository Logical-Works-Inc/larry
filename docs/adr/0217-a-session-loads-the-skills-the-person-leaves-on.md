---
type: ADR
title: "ADR 0217: a session loads the skills the person leaves on"
description: Where a terminal session reads its skills, what it refuses to read and how a tenant turns one off.
resource: /docs/adr/0217-a-session-loads-the-skills-the-person-leaves-on.md
tags: [larry, adr, terminal, skills, security, tenant]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the PTY journey red on the source of main then green; the skills sims and clippy on the build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#795, larry#686, agentskills.io]
---

# 0217: a session loads the skills the person leaves on

Status: accepted, 2026-11-29 (larry#795, part 1 of larry#686).

## Context

A terminal session read no `SKILL.md`, so a person's written way of working never reached the model,
and nothing listed or turned off what would reach it.

## Decision

- A terminal session reads `.agents/skills/<name>/SKILL.md` (the Agent Skills layout) of the folder
  and, on a local door only, of the person's home. An evaluator's session reads no home.
- The text goes in the task turn, ahead of the task, redacted like any file the model is shown. The
  report's `session.skills` names each one by source and BLAKE3 digest.
- Every file is read through `governance::read`: a link anywhere on its path is refused (CWE-59).
- Bounds (CWE-400): 32 KiB a file, 32 skills and 64 KiB a session, 256 entries a directory. A
  directory past that is refused whole, so what is read never depends on listing order.
- The person's entry beats the folder's entry of the same name, loaded or not.
- `/skills` lists each name with on, off or why it is not loaded. `/skills off <name>` and
  `/skills on <name>` write a row of the tenant (`skills_off`, migration 20), at most 256.
- A folder's skill is on until the person turns it off.

## Rejected

- Names only in the system turn, the model reading each file: the person's skills sit outside the
  session copy it can read, and repository text would get system authority.
- Following links in the person's own skills directory: one rule for both roots is simpler, and a
  followed link would let a folder entry reach any file the person can read.
- Folder skills off until turned on: the repository's text already reaches a model through every
  read, and each command it leads to still asks.

## Consequences

- A skill installer that links into `~/.agents/skills` gets "not loaded: a link". Reverse the rule
  for the home root if people report such installers.
- Up to 64 KiB is added to each request of a session. Reverse to names plus a read step if a route's
  window makes sessions with skills end as a refusal.
- `/hooks` is the other half of larry#686 and is not decided here.
