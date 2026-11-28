---
type: ADR
title: "ADR 0174: a repository binds only by its resolved identity"
description: "A repository path that cannot be resolved, or no longer resolves to itself, is a typed binding error. Nothing binds, stores or runs over a path by its spelling."
resource: /docs/adr/0174-a-repository-binds-by-its-resolved-identity.md
tags: [larry, adr, executor, binding, security]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run and clippy, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#496, larry#475, CWE-59, CWE-367, INVARIANTS.md]
---

## Status

Accepted. It amends the E65 binding of ADR 0019: the repo path and its canonical
path are now one value.

## Context

The task owner bound the raw bytes of a path when `canonicalize` failed. A path
removed between authorization and bind then ran under its spelling. A path made a
link before the display bound the link target, outside what was authorized. A
repository root that was not UTF-8 was stored as a lossy copy, and that copy
named another directory.

## Decision

`executor::repo_identity` is the one home. `resolve` is the only lookup the
authorizer, the root store and the owner use. `bound` is what the owner binds:

1. A path that does not resolve is `BindingError::Unresolved` with the field and
   the `io::ErrorKind`. It carries no path.
2. A path that resolves to a name other than its own is
   `BindingError::Changed { field: Symlink }`.
3. Otherwise the resolved bytes are both the resource and the link identity. The
   digest of a path that does not move is the same as before.

`set_tenant_repo_root` refuses a root whose resolved name is not UTF-8 and writes
no row.

A link, `..`, a trailing slash and, on a case-insensitive volume, a letter case
are authorized as one path, so they bind one identity.

## Rejected

- Keep the raw-bytes arm and log it. The effect still binds a spelling.
- Check only in `admit_and_run` before the runtime. The reach resolves again, so
  it would keep its own fallback.
- Store a root as raw bytes. It needs a schema migration for a name no operator
  has asked for.

## Consequences

- A path that moves between authorization and the gate is `exec gate:` and exit 1.
  One that moves between admission and the reach is a sealed rejected report.
- A swap after the last resolve and before `git clone` is still open. Closing it
  needs the clone to run from a held directory descriptor.
- An operator with a non-UTF-8 repository root must rename it.

## Reverse when

A held descriptor replaces the path from authorization to clone. Then the
identity is the descriptor, and the second resolve goes.
