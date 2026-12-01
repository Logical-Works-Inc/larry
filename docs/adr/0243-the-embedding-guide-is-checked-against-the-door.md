---
type: ADR
title: "ADR 0243: The embedding guide is checked against the door"
description: Why docs/embedding.md is the one guide for embedders and a test reads larry run's source to keep it true.
resource: /docs/adr/0243-the-embedding-guide-is-checked-against-the-door.md
tags: [larry, adr, docs, embed]
generated: {by: claude-code, at: 2026-12-01}
verified: {by: claude-code, method: tests/embed_docs.rs red then green, cargo test --doc, cargo doc with no warning, 2026-12-01}
status: accepted
stale_after: 2027-06-01
sources: [larry#889, ADR 0241, ADR 0242, SD-7]
---

# 0243: The embedding guide is checked against the door

Status: accepted, 2026-12-01 (larry#889).

## Context

Larry 0.0.3 is on crates.io for moo to embed (ADR 0242). An embedder needs one place that
says what `Host` gets, what the rules are and what `larry run` prints. A guide kept by hand
drifts from the code, and SD-7 says no doc claims what the code does not do.

## Decision

- `docs/embedding.md` is the one guide. The README and the docs index point to it.
- `tests/embed_docs.rs` reads every `"event": "<name>"` that `src/bin/larry/run_cli.rs`
  prints and fails when the guide's table misses one. The list comes from the source, not
  from the test.
- `embed`'s rustdoc carries a `no_run` example that `cargo test --doc` compiles.
- `docs/changelog.md` records each release for a person, an embedder and an operator.

## Consequences

- A new event without a guide row fails the suite. The test found the `other` line on day one.
- docs.rs shows the front page and the example from the next published version on.

## Rejected

- A list of events kept in the test: it drifts with the code exactly as the guide would.
  Reversed if `run_cli.rs` stops naming events as string literals.
- Release notes as the only docs: they are not versioned with the code, and docs.rs never
  shows them.
