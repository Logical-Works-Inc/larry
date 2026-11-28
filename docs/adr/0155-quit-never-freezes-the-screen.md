---
type: ADR
title: "ADR 0155: quit never freezes the screen"
description: "A quit gives the screen back first, cancels the running command and the model call, waits at most five seconds for the session and then leaves it to the process exit."
resource: /docs/adr/0155-quit-never-freezes-the-screen.md
tags: [larry, adr, tui, cancellation, model]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#522, larry#475, larry#75, larry#242, larry#412, INVARIANTS.md]
---

## Status

Accepted.

## Context

Ctrl+D on an empty composer and `/quit` joined the session thread on the UI thread,
before the screen was restored. A cancel already killed a running command, but a model
call in flight heard nothing, so the alternate screen froze until the gateway answered or
the route timed out.

## Decision

- `tui::run` restores the screen, then stops the session.
- `Worker::finish` sets the cancel flag and waits at most 5 s for the thread to end. A
  session still running then is left to the process exit. Larry exits 1 and names it:
  `the session did not stop within 5 s of quit`.
- The thread is waited for once. A `drop` after `finish` waits for nothing, and a dropped
  worker waits no longer than `finish`.
- A running command's group is killed within one 25 ms poll, as before (larry#242).
- A session's model call hears the same flag. `ModelClient::send_unless` runs the
  exchange on a thread named `larry-model-call` and returns `ModelError::Cancelled`
  within one poll. This covers Esc and `session/cancel` too. A call with no cancel to
  hear stays on the caller's thread.
- A call in flight polls `Observer::interrupts_call`, which is `cancelled` unless an
  observer says otherwise. The poll repeats for as long as the gateway takes, so it answers
  from state alone. `sim_a_call_is_interrupted_exactly_when_the_session_is_cancelled`
  holds that default.
- A cancelled call settles its budget hold as spent: the gateway may still bill it.

## Recovery

A session left at the bound dies with the process, as under kill -9. Nothing new is
needed: the next start reaps the command groups left in the ledger and recovers
`journals/<task>.journal` as `<task>.recovered` without running the task again (larry#75,
ADR 0023, ADR 0094).

## What this does not do

`lgwks_std::http` takes no cancel, so the socket is not closed by the cancel. The left
thread ends at the route's deadline, or with the process. Its client holds it and sends
nothing more while it is open. A git child of a session left at the bound is not killed.

## Rejected

- A bounded join alone. Each quit during a model call would wait the whole bound, and the
  session would die unsealed.
- An HTTP client of our own with a socket to close. It is a second HTTP stack beside
  `lgwks_std::http`.
- A join with no bound. A held store or a hung git then holds the person's shell.

## Consequences

A session cancelled during a model call seals a report with no usage for that call. A
session held past 5 s in a workspace copy or a store wait is cut off, and the next start
cleans up after it.

## Reverse when

`lgwks_std::http` takes a cancel, so the exchange ends on the caller's thread. Or a
measured session needs more than 5 s to seal after a cancel.
