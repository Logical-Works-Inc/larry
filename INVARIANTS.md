---
type: Invariants
title: Larry invariants
description: The index of the runtime rules; each organ's rules are one part under docs/invariants/.
resource: /INVARIANTS.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-02}
verified: none
reviewed: {by: claude-code, method: rules moved to docs/invariants/ word for word, larry#871 and larry#1054}
status: public-alpha
stale_after: 2026-12-16
sources: [/AGENTS.md, larry#871]
---

# Larry invariants

One line per rule: the rule, why it holds, the test that enforces it. A correction replaces its line.
Changing a runtime rule is a specification change, never a refactor.

Each organ's rules are in one part under `docs/invariants/`, read with this index as one document, as
CODEBOOK.md is (larry#871, ADR 0205). A line holds at most 400 characters (`larry governance`); a rule that
needs more continues on nested lines under its first. A new rule goes into its organ's part; a part past
120 lines splits into the next.

- [General](/docs/invariants/01-general.md)
- [Runtime (crates/larry-runtime), part 1 of 2](/docs/invariants/02-runtime-1.md)
- [Runtime (crates/larry-runtime), part 2 of 2](/docs/invariants/03-runtime-2.md)
- [Runtime effects and authority](/docs/invariants/14-runtime-effects.md)
- [Runtime admission and questions](/docs/invariants/15-runtime-admission.md)
- [Contracts (crates/larry-contracts)](/docs/invariants/04-contracts.md)
- [Workspace and dependencies, part 1 of 3](/docs/invariants/05-workspace-1.md)
- [Workspace and dependencies, part 2 of 3](/docs/invariants/06-workspace-2.md)
- [Workspace and dependencies, part 3 of 3](/docs/invariants/07-workspace-3.md)
- [Product, part 1 of 2](/docs/invariants/08-product-1.md)
- [Product, part 2 of 2](/docs/invariants/09-product-2.md)
- [Build](/docs/invariants/10-build.md)
- [Executor, part 1 of 3](/docs/invariants/11-executor-1.md)
- [Executor, part 2 of 3](/docs/invariants/12-executor-2.md)
- [Executor, part 3 of 3](/docs/invariants/13-executor-3.md)
