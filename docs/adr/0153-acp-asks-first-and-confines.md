---
type: ADR
title: "ADR 0153: larry acp asks first and confines unless a container is proven"
description: "Every ACP step is put to the client; commands run on the host only where the host shows it is a container."
resource: /docs/adr/0153-acp-asks-first-and-confines.md
tags: [larry, adr, executor, acp, confinement, approval]
generated: {by: claude, at: 2026-11-28}
verified: {by: claude, method: lgwks-box cargo nextest run --locked on the Linux build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#507, larry#475, larry#278, INVARIANTS.md, agentclientprotocol.com tool-calls and prompt-turn, cgroups(7)]
---

## Context

`larry acp` answered every approval itself and ran every command on the host.
A command runs with `HOME` set to the session directory, so a model's
`rm -rf ~` deleted the client's folder with no question asked. ADR 0035 left
the isolation to whoever set `model.command`. Nothing checked it.

## Decision

- Every command, read and edit is a `session/request_permission` request. The
  options are `allow-once`, `allow-always` (this prompt only) and `reject`.
  `allow-once` is first, so a client that takes the first allow takes the
  narrowest one. Only a `selected` answer naming an offered allow runs.
- A reject declines the step and the model is told. `cancelled`, or a
  `session/cancel`, cancels the prompt. An error, a malformed answer or no
  answer in `LARRY_ACP_PERMISSION_MS` (default 600,000) ends the prompt as a
  refusal. Nothing runs.
- `Isolation::Host` needs a container proof, read once as the process starts
  by one owner (`executor::container_proof`): a regular file `/.dockerenv` or
  `/run/.containerenv`, or a cgroup v2 path that names a container instance. No
  environment variable counts. An unreadable proof is no proof. The result is
  one line on standard error.
- With no proof the session runs in the confined copy of ADR 0046. The change
  reaches the folder only after a second ask that shows the whole diff, with no
  "always". A host that cannot confine ends the prompt as a refusal.
- `model.command` is needed only on the host. A confined session needs the five
  other executor scopes, `net.egress` among them (ADR 0151).

## Rejected

Keep the host and only add the ask. A client that allows everything by itself
(Harbor's runner does) then gives the model the user's whole account outside a
container.

Trust a variable such as `container=docker`. Any parent process can set it.

Reverse this ADR if a signed policy approver (larry#278) or a Nova handle gives
a proof that these three facts miss on a host operators use.

## Consequences

- Harbor in a task container with a marker or a named cgroup works as before,
  plus one ask per step. A container with none of the three facts runs
  confined: it needs Landlock or Seatbelt, and a command there cannot reach the
  rest of the image.
- A confined session's report carries its diff, so `larry verify` can now accept
  it (exit 0). A host session's report still carries none.
- The client's answer shares the input with its other frames. A client that
  sends more than 64 frames before it answers is read too late and gets the
  timeout refusal. This fails closed.
- Neither #278 nor a Nova handle exists in Larry today, so only the three facts
  open the host.
- A command that needs a file outside the copy, a shared scratch directory or a
  FIFO in the folder does not find it in a confined session.
- On macOS a confined command can remove its copy's own root (`rm -rf ~`). No
  change is then offered. On Linux the root stays and the deletion is offered.
  The folder is unchanged on both until a person allows a change.

## Proof

`sim_acp_approval_a_home_wipe_is_asked_first_and_confined` failed before the
change: the folder was deleted with no ask. After it the command is shown
first, a reject runs nothing, and an allow runs it in a copy.
`sim_acp_approval_answers_each_get_their_exact_outcome` draws 28 sessions over
seven kinds of answer. `sim_acp_permission_*` and `sim_container_*` cover the
container path, which the journey host cannot reach.

## Traceability

Issue #507. The invariant line is in INVARIANTS.md.
