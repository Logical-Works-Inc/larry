---
type: Checklist
title: Larry ship checklist
description: Every PR left in the plan, in ship order, with the proof that closes it; each shipping PR ticks its own line.
resource: /docs/product/SHIP.md
tags: [larry, plan, checklist, ship]
generated: {by: claude-code, at: 2026-11-06}
verified: {by: claude-code, method: gh issue list and the merged PRs read 2026-11-24}
status: live
stale_after: 2026-12-06
sources: [/docs/product/README.md, larry#114, larry#125, /docs/adr/0002-ship-checklist.md]
---
# Ship checklist
## How a session ships the next item
1. Take the first issue the work graph #423 lists as ready (`is:open label:leaf -label:claimed -is:blocked`, `P0` first), and add `claimed`. Its line here, when it has one, ships in the same PR. A newer Director order beats this order; record it in #423.
2. Read the issue, then work it as AGENTS.md says: research, plan, build in the run path, the Gates, a PR whose body says `Closes #N`, merge on green.
3. In that same PR, tick the line and append `PR #M, <the measured number>`; the squash SHA appears only at merge, so `git log` holds it. A line is ticked only when its proof ran and printed.
4. New work enters as an issue under its epic in #423, with a `P` label and `leaf` or `epic`. Never delete a line: tick it, or strike it with the reason and the Director's order.

## Where the lines are

Each section is one part under `docs/product/ship/`, read in order after this index (larry#871). The
next PR is the first open line across the parts. A line holds at most 400 characters; a line that needs
more continues on nested lines under its first.

- [Shipped](/docs/product/ship/01-shipped.md)
- [Weekend ship: Larry v0.1, the executor](/docs/product/ship/02-weekend-ship-larry-v0.md)
- [Track 0: estate alignment](/docs/product/ship/03-track-0-estate-alignment.md)
- [Track 1: the runtime on lgwks_runtime](/docs/product/ship/04-track-1-the-runtime.md)
- [Track 2: the operator agent, the Copilot answer](/docs/product/ship/05-track-2-the-operator.md)
- [Benchmarks](/docs/product/ship/06-benchmarks.md)
- [Track 4: learning, against Harness²](/docs/product/ship/07-track-4-learning-against.md)
- [Sweep #200: safe for first real use](/docs/product/ship/08-sweep-200-safe-for.md)
- [Human frontend](/docs/product/ship/09-human-frontend.md)
- [Holds and open design](/docs/product/ship/10-holds-and-open-design.md)
