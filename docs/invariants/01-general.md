---
type: Invariants
title: Larry invariants, General
description: The General rules of INVARIANTS.md, one rule per line.
resource: /docs/invariants/01-general.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-02}
verified: {by: claude-code, method: rules moved from INVARIANTS.md word for word, larry#871}
status: public-alpha
stale_after: 2026-12-16
sources: [/INVARIANTS.md, larry#871]
---

# Larry invariants: General

- Governance temp-path scans retain parsed trees and their verdicts only inside one workspace snapshot (`temp_paths::snapshot`), keyed by exact source bytes and bounded at 16 MiB, while follow names resolve against the live tree (`temp_paths::follow`); changed bytes are reparsed and re-analysed,
  - so malformed or changed source never uses a stale tree or verdict. Why: repeated checks paid tree-sitter's parse and tree-walk cost while a stale tree could hide a refusal. Test: `governance::tests` (`a_hundred_checks_of_the_tree_print_their_percentiles`, `a_cached_parse_is_invalidated_when_a_source_changes`).
- A governed Markdown line holds at most 400 characters outside fenced code; INVARIANTS.md and the ship checklist are indexes over parts, and a line that needs more continues on nested lines under its first. Why: the 120-line law was met by packing, 9,138 characters on one line (larry#871, ADR 0248).
  - Test: `governance::sim_markdown::sim_a_governed_line_past_400_characters_is_refused`.
- Each test an invariant names as its proof is defined in the tree. Why: a renamed test left a rule citing a proof that no longer ran (larry#871). Test: `tests/invariant_cites.rs` (`every_test_an_invariant_cites_is_a_test_in_the_tree`).
