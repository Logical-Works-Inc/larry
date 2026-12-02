---
type: ADR
title: "ADR 0251: A change goes back whole at any size"
description: Why a change over the 1 MiB review bound is still offered and applied whole.
resource: /docs/adr/0251-a-change-goes-back-whole-at-any-size.md
tags: [larry, adr, executor, workspace, handoff]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: sim_a_change_over_the_bound_goes_back_whole, 2026-12-02}
status: accepted
stale_after: 2027-06-02
sources: [larry#905, larry#904, larry#206, ADR 0249, git-apply(1)]
---

# 0251: A change goes back whole at any size

Status: accepted, 2026-12-02 (larry#905).
Approved-By: AskUserQuestion e804ce48-7229-436c-af70-29b1b3a98d7b/toolu_01YQGcGifpTjzge7zZTs4FT8
Director answer: "IT WILL MATCH CLAUDE CODE AND CODEX"

## Context

With ADR 0249, `cargo test` runs inside the sandbox and writes `target/` into the work tree.
The change then passed the 1 MiB review bound (larry#206) and was refused whole. Measured live
on 2026-12-02: Larry's Rust tasks fell from 22/24 to 1/24, 23 of them "the change is over 1 MiB".
Claude Code and Codex write every file a command makes straight into the folder, at any size.

## Decision

- The diff streams once: its first 1 MiB is kept for the review, and every byte goes to
  `change.patch` in the private workspace directory, which no confined command can read or write.
- A change over the bound is offered like any other. The review shows its first 1 MiB and a line
  with its whole size.
- On a yes, `change.patch` is applied only when it hashes to the sealed BLAKE3 digest of the whole
  diff, through the same atomic `git apply`. A missing or altered `change.patch` is refused typed.

## Consequences

- The folder ends as it would under Claude Code or Codex, build output included.
- Rejected: dropping files by a name list (`target/`, `__pycache__/`), which silently drops a file
  a person wants. Rejected: redirecting build output with `CARGO_TARGET_DIR`; the Director's answer
  was to match Claude Code and Codex, which leave it in the folder.
- A measurement that would reverse this: a task whose whole change cannot be applied in bounded
  time or disk.
