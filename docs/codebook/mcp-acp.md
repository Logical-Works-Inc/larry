---
type: Codebook
title: Larry codebook, mcp and acp
description: The mcp and acp part of CODEBOOK.md.
resource: /docs/codebook/mcp-acp.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: mcp and acp

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `mcp`, `mcp::tasks`, `executor::mcp_servers`, | `executor::mcp_probe` what `/mcp` shows: each stored server asked for its tools at once over `mcp::wire`, 10 s each, under the tenant's limits row, every answer bounded and a server that gives none listed as down with why, simulated in `mcp_probe::sim` (larry#685); |
| `executor::mcp_probe` | `executor::mcp_servers` the MCP servers a person added (`larry mcp` with `add`, `list` or `remove`, rows in `executor::ledger::mcp`), each command judged before the write (larry#726, ADR 0200). The `larry mcp` server; `larry_submit_task` runs the executor (ADR 0008); |
|  | `tasks` the four runners, the 20 held runs with their cancel tokens and the one writer, simulated in `mcp::tasks::sim` and, with the reader and runners together, `mcp::tasks::sim::reader`, and `executor::watch` the cancel and progress a run's owner steers it by, simulated in `executor::watch::sim` (larry#506, ADR 0165); |
|  | `mcp::wire` the stdio framing and envelope; `mcp::modern` the stateless 2026-07-28 era; `mcp::legacy` the initialize lifecycle of the four earlier revisions; `mcp::tools` the one tool, `larry_submit_task` |
| `acp` | `larry acp`: the Agent Client Protocol agent Harbor drives; each prompt a terminal session (ADR 0035); `acp::tests` its protocol surface with no executor behind it; `acp::sim_acp` the seeded adversarial simulations of that surface; |
|  | `session/close` frees a session's slot (ADR 0102), simulated in `acp::sim::close`; refused requests, a lost ledger, torn input and a log that cannot be written in `acp::sim::faults` (larry#735); |
|  | `acp::updates` the running prompt's updates, the model's draft among them as `agent_thought_chunk` (larry#508, ADR 0239), `acp::permission` the `session/request_permission` ask before every step and before the change is applied (larry#507, ADR 0159), the container path simulated in `acp::sim_permission`; |
|  | `executor::container` the one owner of the proof that this host is a container, simulated in `executor::container::sim` |
