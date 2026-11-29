---
type: ADR
title: "ADR 0183: a listing runs only what the person added"
description: The MCP servers Larry may start are only the commands larry mcp add stored, per tenant, judged before the write.
resource: /docs/adr/0183-a-listing-runs-only-what-the-person-added.md
tags: [larry, adr, mcp, executor]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#685, larry#726]
---
# ADR 0183: a listing runs only what the person added

## Status

Accepted. Main holds 0179, and open pull requests name 0180 to 0182 and 0184.

## Context

larry#685 asks `/mcp` to list the MCP servers Larry is configured with and the tools of each.
Larry served MCP (ADR 0008) and had no server configuration. Starting a stdio server is
running a program with the person's authority. A configuration read from the folder Larry
works in would let a repository name that program.

## Decision

- `larry mcp add <name> <program> [args...]`, `list` and `remove` keep servers in
  `executor.db`, per tenant. Nothing is read from the folder.
- The program is a full path or a bare name looked up on PATH. A relative path is refused,
  because it would name a file of whatever folder Larry starts in. A leading `-` is refused.
- The count is judged in the statement that writes: 16 servers a tenant. A command is at
  most 8 KiB. A refused command writes nothing.

## Consequences

- This part starts no server. The listing and `/mcp` follow in larry#685 and start only the
  commands stored here.
- `larry mcp` with no word still serves MCP.
- Rejected: reading `.mcp.json` from the folder. Opening a repository would then be enough to
  have its program run by the next listing.
- Rejected: one pull request for the whole of larry#685. It planned about 130 mutants, and
  the verdict job reads at most 100 artifacts.
- Reversed if a person's servers must travel with a repository: the file is then read only
  after a yes that shows the command.
