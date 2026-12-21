---
type: Codebook
title: Larry codebook, model
description: The model part of CODEBOOK.md.
resource: /docs/codebook/model.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: `larry governance` printed `PASS: document structure and governance inventory` and `cargo nextest run -E 'test(/governance|ship|toolchain|readme/)'` passed 209 of 209, 2026-12-15}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: model

## Root crate (the `larry` binary)

| Module | Owns |
|---|---|
| `model` | The blocking completion client, one adapter per provider kind (OpenAI chat, Anthropic Messages, OpenAI Responses), built per task over its route; no gateway or model is compiled in (ADR 0003, 0039, larry#205, larry#546, ADR 0119) |
| `model::client`, `model::exchange`, `model::limiter`, | `exchange` the one HTTP exchange, on its own thread when a cancel is heard, so a cancelled call returns within 25 ms and settles as spent (larry#522, ADR 0157), simulated in `model::exchange::sim`; every exchange of a client goes through its one kept connection, the route's address rule set on it once (larry#692, ADR 0172), |
| `model::pacing` | simulated in `model::exchange::sim::pool` and timed in `pool_latency_tests.rs`. `pacing` alone sets when a refused call is sent again: full jitter from a stream the run names, on top of any `Retry-After`, which it reads as seconds or an HTTP-date, at most one day (larry#509, ADR 0158), simulated in `pacing::sim`. One exchange per attempt, |
|  | retried within the `RetryPolicy`, its deadline read on the injected `lgwks_runtime::kernel::clock::Clock` the caller passes to `ModelClient::new`, never the wall (larry#436); the call reserves its request size as pending tenant-route tokens and micros in the update that checks them, |
|  | settling to the reported usage priced in whole micro-dollars once answered, to the reservation when the gateway reports no `usage` and never to zero (larry#204, CWE-770), released on failure (ADR 0118); |
|  | `limiter` holds that arithmetic over a book, the executor's store or memory for a client with none (larry#672, ADR 0174), simulated in `tests/sim_model_client/clock.rs`, `tests/sim_model_budget.rs`. |
|  | `model::destination` judges every address a remote door's stored route dials, through the one rule in `model::route_transport`, and reads `LARRY_MODEL_RESOLVE` for `https` names (larry#510, ADR 0170), simulated in `model::destination::sim` |
| `model::stream`, `model::stream::sim` (`sim_stream.rs`) | A session request asked to stream with its kind's prompt-cache hints (a per-tenant-and-route `prompt_cache_key`, Messages `cache_control` breakpoints), and `Gather`, which reads each kind's server-sent events into the drafts a person sees and the reply document `model::wire` judges; |
|  | `model::exchange::post_streamed` carries the events over a bounded channel from `lgwks_std::http::Client::post_stream_with` (larry#508, ADR 0239) |
| `model::config`, `model::route`, `model::select` | Key read from the route's variable (never shown; a stored route's is `LARRY_KEY_<TAG>_*` under its own tenant's tag and no other's, refused at add and again at resolve, larry#328), kind (`LARRY_MODEL_KIND` on the `env` route), temperature sent only when pinned, timeout, retry with an unset backoff of zero like the executor, |
|  | tenant token and money limits, the `env` route; the route (id, kind, URL, model, key variable, residency, prompt template sealed by hash), its HTTPS-or-loopback transport check, the destination rule a remote door applies to a stored route (a private or reserved address literal, |
|  | a numeric spelling of one or a local name is refused before the key is read, larry#627, ADR 0150), every named kind served by its wire adapter, the versioned price table `route price` bumps, its checks and the resolver (larry#201, larry#204, larry#205, larry#328, larry#531, larry#539, larry#546, ADR 0118, ADR 0119, ADR 0126, ADR 0127); |
|  | `select` filters stored routes by binding, residency (`LARRY_RESIDENCY` and the stored policy) and budget, then ranks the survivors with the shipped Qwen ranker and seals the method, ranking, scores and pin (larry#202, ADR 0131) |
| `model::wire`, `model::wire::tools` (`wire_tools.rs`), | The request body and the reply parser per kind (path, auth, body, usage, finish in one adapter), `tools` the offered tools, call and result turns and the calls of a reply in the chat shape, whole or streamed (larry#712, ADR 0185), in the Messages `tool_use` shape (larry#713, ADR 0196) |
| `model::wire::sim` (`sim_wire.rs`) | and in the Responses `function_call` shape (larry#714, ADR 0238), a reply's calls in one turn and, on Messages, their results in one (larry#753, ADR 0211), temperature only when pinned, cached and written tokens in every provider shape; the seeded body, usage and refusal round trips (larry#205, larry#546, |
|  | larry#230, ADR 0043, ADR 0119) |

## Invariants the module map carries

- `model` retries only 429 and 5xx and never shortens a `Retry-After` of a day or less (ADR 0003, 0158).
