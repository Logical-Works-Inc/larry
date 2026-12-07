---
type: ADR
title: "ADR 0255: the confinement's scratch is the copy's own tmp, and a rule path that is gone is named"
description: "Confine::new refuses a scratch that is not the workspace copy's direct tmp, and probe names a tree or scratch gone before setpriv instead of the wrapper's opaque exit."
resource: /docs/adr/0255-landlock-probe-path.md
tags: [larry, adr, confinement, landlock]
generated: {by: opencode, at: 2026-12-07}
verified: {by: opencode, method: two new sims failed on main and pass after, lgwks-box cargo nextest, 2026-12-07}
status: accepted
stale_after: 2027-06-07
sources: [larry#557, docs/invariants/08-product-1.md, src/executor/confine.rs, setpriv(1), landlock(7)]
---

## Context

`setpriv` opens every path a `--landlock-rule` names before it restricts the
process, so a rule path that is gone at that moment refuses the whole command:
`could not open file for landlock: <path>: No such file or directory`. Larry built
those rules once in `Confine::new` and never re-read them, so a scratch directory
removed between the build and the probe surfaced as the wrapper's opaque exit, not
as a path refusal naming what had gone (larry#557).

`Confine::new` also accepted any existing scratch directory. The scratch is the
second writable root and the probe writes just beside it. A scratch inside the
state tree but beside the workspace copy, or the copy itself, makes the probe's
"outside" path a path the confinement hides or grants: the probe then cannot prove
that a write beside the workspace is refused, and a command could write
`executor.db` (ADR 0081).

## Decision

- `Confine::new` refuses (`ConfineError::Scratch`) a scratch whose parent is not
  the workspace copy, the tree's parent. The copy's own `tmp` is the one layout a
  session, a briefed task and a one-shot run already use, so nothing else moves.
- `probe` re-reads the tree and the scratch immediately before it starts the
  wrapper. A path that is gone is `ConfineError::Path` naming it with the system's
  `NotFound`, never `ConfineError::Probe` carrying the wrapper's exit.
- The probe script, the wrapper and every rule path stay as they were: no retry,
  no recreated scratch and no weaker profile.

## Rejected

- Retrying the wrapper after `setpriv` fails: a retry hides a vanished path and
  would run a command whose confinement was never proved.
- Recreating the scratch at the probe: a new directory at the name is not the
  copy's own `tmp` the command was told is `TMPDIR`.
- Keeping a state-tree scratch: `setpriv` would grant write beneath the state
  directory the rules mean to hide.

## Consequences

A caller that named a scratch elsewhere is refused typed before a wrapper runs.
The copy's own `tmp` confines as before. A path removed under a live command is
still the wrapper's refusal there, but the probe now names it first.

## Proof

- `executor::confine::sim::faults::sim_confine_a_scratch_outside_the_copy_is_refused_naming_it`
  and `sim_confine_a_scratch_gone_before_the_probe_is_refused_naming_it` failed on
  main's source and pass after (lgwks-box, toronto, 2026-12-07).
- `test(~confine) or test(~island)`: 140 of 140 on toronto.

## Traceability

Issue #557, part of #271. larry#243, ADR 0046; larry#322, ADR 0081; larry#498,
ADR 0182; larry#595, ADR 0140.
