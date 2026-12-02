---
type: Codebook
title: Larry codebook, eval
description: The eval part of CODEBOOK.md.
resource: /docs/codebook/eval.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: eval

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `eval`, `eval::sim_eval`, | `larry eval`: one arm over a matched set, origins, outcomes, the scorecard priced by the route's table when it declares one else by `LARRY_EVAL_PRICE_*` (ADR 0009, ADR 0127), peak RSS in KiB when Linux exposes VmHWM, and `EvalError::Stopped`, the partial card of an arm a fault stopped (ADR 0101); |
| `eval::sim_eval::faults` (`sim_faults.rs`: | every origin it cannot remove is one `Fault::OriginKept` event on the settings' `Faults` channel through the one `KeptOrigins`, and a line the operator's channel refuses puts the origin on the card and ends the finished arm as `EvalError::Unreported` (larry#527, ADR 0178); |
| the seeded origin, verifier and state-directory faults, | a task with `"path": "session"` runs through `executor::run_session` under `Isolation::Host`, the call `larry acp` makes, then its acceptance commands each run as `sh -c` through `executor::run_command` in its origin and only every pass is accepted, and its card result names its path (larry#217); |
| larry#576) | the seeded simulations of its scoring and set checks |
| `eval::set` | The bounded task set and its typed refusals, checked before any task runs; each task's `"path"` parses into `EvalPath` (`command` when absent, `session` for the terminal path) and anything else is `SetError::UnknownPath` (larry#217) |
| `eval::score` | Whole-number prices and costs, nearest-rank percentiles, the card and its peak RSS field; an incomplete cost prints `unknown` per accepted task (larry#340, larry#217) |
| `eval/matched-v1.json`, `eval/errands-v1.json` | The shipped matched task set, 14 POSIX sh tasks whose `session-path` task carries `"path": "session"` for the `larry acp` session path, plus a multi-file task; 12 Rust errands with hidden tests, the cache benchmark's set (larry#230) |
