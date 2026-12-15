---
type: Overview
title: Larry
description: Larry, the agent harness from Logical Works that asks before it acts and accounts for every effect. Public alpha.
resource: /README.md
tags: [larry, specification, agent-runtime]
generated: {by: claude-code, at: 2026-11-09}
verified: {by: claude-code, method: `larry governance` printed `PASS: document structure and governance inventory` and `cargo nextest run -E 'test(/governance|ship|toolchain|readme/)'` passed 209 of 209, 2026-12-15}
status: public-alpha
stale_after: 2026-12-30
sources: [Director orders 2026-09-15 to 2026-11-30, src/bin/larry.rs, larry#858]
---

# Larry

> **ALPHA. ZERO SECURITY GUARANTEES. ZERO CONTRIBUTIONS.**
> Larry is alpha-stage software from Logical Works Inc. It carries no security guarantee of any kind: do not
> point it at data, accounts, credentials or machines you cannot afford to lose, and do not expose `larry mcp`
> to an untrusted network or peer. Interfaces, wire formats and stored data change without notice. This
> repository accepts no contributions: outside pull requests and issues are closed unread. Report a
> vulnerability privately as `SECURITY.md` describes.

Larry is an always-on agent harness: a persistent assistant with disposable workers, explicit authority,
accountable effects and measurable learning. Every effect passes one journal: a durable intent before the call,
a recorded authorization, a fence re-check at dispatch and a receipt after it. Replay is bit-identical, tenants
never share state, and cancellation stops new work. A question to a person survives a restart, and its
expiry is never consent.

## What is here

- One crate, `lgwks_larry` (ADR 0253). `larry::contracts` (`src/contracts/`): the pure typed contracts
  (commands, events, effects, authority, replay). `larry::runtime` (`src/runtime/`): the headless
  journal-authoritative runtime on `lgwks_bot` (clock, journal file, fence, gate, retry), with falsifier and
  seeded simulation suites.
- `larry`: with no word, the terminal frontend. It runs real sessions, asks before every command and runs
  each command in a confined copy of the folder (ADR 0045, ADR 0182). `larry help` lists every word below:
  - `larry mcp`: a stateless MCP 2026-07-28 server; `larry mcp add|list|remove` keep the servers a session may
    start (ADR 0200). Its `larry_submit_task` tool runs a typed task through the
    executor and reports success only when the sealed run is accepted (ADR 0008).
  - `larry acp`: an Agent Client Protocol agent, the way Harbor runs Terminal-Bench 2.0. Each prompt is a terminal
    session that asks the client before every step, under a `LARRY_POLICY` naming `net.egress` (ADR 0151). Its
    commands run in a confined copy of the folder unless the host proves a container; only there do they run in
    the folder, under `model.command` (ADR 0035, ADR 0159).
  - `larry exec`: runs one task document in a fresh clone. `acceptance` is a list of argv lists. First run:
    1. Set `LARRY_STATE_DIR` to a directory you own.
    2. Pipe a task to `larry exec > report.json`, where the task is
       `{"repo":"<path>","base":"HEAD","acceptance":[["cargo","test"]]}`.
    3. Run `larry verify < report.json`.

    A task may also name `shell`, `timeout_ms` and `deadline_ms`, each under its tenant's ceilings:
    `LARRY_EXEC_MAX_TIMEOUT_MS`, `LARRY_EXEC_MAX_DEADLINE_MS`, `LARRY_EXEC_SHELLS` and `LARRY_EXEC_BASES`.
    A task past one is refused with nothing cloned (ADR 0111). Each command runs confined with no network.
    A task asks with `"network": true`, under `net.egress`. `LARRY_EXEC_OPEN=1` runs it open (ADR 0182).
  - `larry verify` and `larry key`: check a sealed receipt offline; `larry key rotate` rotates the key (ADR 0006).
  - `larry limits`, `larry floor`, `larry withdraw` and `larry task`: a tenant's command limits (ADR 0181), the
    proof floor of a repository (ADR 0215), its running tasks (ADR 0221), each session's step checkpoint (ADR 0244).
  - `larry code` runs one stdin program in the code mode sandbox (ADR 0232); `larry model` one completion (`net.egress`).
  - `larry run <instruction>`: no screen, JSON lines out, `y` on stdin runs; embed: `lgwks_larry::embed::run` (ADR 0241, 0242).
  - `larry route`: `add`, `list`, `remove`, `default` and `resolve` the routes a tenant owns: where its model
    calls go, which `LARRY_KEY_<TAG>_*` variable holds the key, and the country where the provider processes the
    data (ADR 0039, ADR 0085).
  - `larry eval`: scores one model arm over a matched task set, such as `eval/matched-v1.json` (ADR 0009).
    Set `LARRY_EVAL_PRICE_IN` and `_OUT`, and `_CACHED` and `_CACHE_WRITE` for cache rates (ADR 0043).
  - `larry serve`: the HTTP host on `LARRY_SERVE_ADDR` (default `127.0.0.1:8787`) over `LARRY_STATE_DIR`;
    `larry serve key <tenant>` prints a tenant's bearer key once, `GET /healthz` is open liveness,
    `GET /t/{tenant}/healthz` the keyed tenant probe, `POST /t/{tenant}/tasks` runs a task (ADR 0228),
    `/t/{tenant}/receipts` lists and reads its sealed reports (ADR 0237), and SIGTERM drains it. With `LARRY_SERVE_TLS_CERT` and
    `LARRY_SERVE_TLS_KEY` naming PEM files it serves TLS only; without them every non-loopback bind is refused.
    `larry serve revoke <tenant>` revokes a key, and startup refuses past 65,536 keys (ADR 0021, ADR 0022,
    ADR 0040, ADR 0188, ADR 0192).
  - `larry governance`, `larry tracker`, `larry mascot` and `larry mutants`: the repository's own document,
    tracker, mascot and mutation verdict checks (ADR 0010, ADR 0014, ADR 0098).

## Install

```sh
rustup toolchain install 1.100.1 --profile minimal  # or: cargo +1.100.1 install lgwks_larry --version 0.0.5 --locked
cargo +1.100.1 install --git https://github.com/Logical-Works-Inc/larry --tag v0.0.5 --locked  # never reads rust-toolchain.toml
```
`larry mcp` reads `LARRY_STATE_DIR` and a route: add one per tenant, for example a local 9router gateway.
A route names the variable that holds its key: `LARRY_KEY_<TAG>_<NAME>`, where `<TAG>` is your state
directory's own tenant tag. The add prints the exact variable to export, and an add naming any other
tenant's variable is refused and names the prefix to use:

```sh
larry route add local --url http://127.0.0.1:20128/v1 --model my-model --key-env LARRY_KEY_ROUTER --residency CA --default
route key-env LARRY_KEY_ROUTER is not this tenant's: it must start with LARRY_KEY_1A2B3C4D5E6F7A8B_
larry route add local --url http://127.0.0.1:20128/v1 --model my-model --key-env LARRY_KEY_1A2B3C4D5E6F7A8B_ROUTER --residency CA --default
{"route":"local","saved":true,"made_default":true,"key_env":"LARRY_KEY_1A2B3C4D5E6F7A8B_ROUTER"}
export LARRY_KEY_1A2B3C4D5E6F7A8B_ROUTER=<your key>
```
The key is never stored. Or export `LARRY_MODEL_URL`, `LARRY_MODEL` and `LARRY_MODEL_KEY` together as the
route `env`. With neither, a task with a goal is refused as `executor_not_connected`.

## Embed it

Add `lgwks_larry = { version = "0.0.5" }`, implement `lgwks_larry::embed::Host` (only `approve` is
required) and call `lgwks_larry::embed::run`. Each step runs in a confined copy, and the folder changes only when your
host says yes. Read [Embed Larry](/docs/embedding.md); it also has the `larry run` line protocol for any other
language. What each release changes: [the changelog](/docs/changelog.md).

Start with the [product plan](/docs/product/README.md), the [specification index](index.md) and
[specification.md](specification.md). Rules: [AGENTS.md](AGENTS.md), [GOVERNANCE.md](GOVERNANCE.md), INVARIANTS.md
(with tests), [log.md](log.md) (to 2026-10-13); map under [docs/](/docs/README.md), sources in [research-ledger.md](research-ledger.md).

## License

Larry is licensed under the Hippocratic License 3.0 (HL3-FULL, every module) plus Logical Works Inc.'s
Additional Ethical and Legal Conditions, both in LICENSE. The additional conditions bar, among other things,
stalkerware and coercive control, impersonation, the practices banned by Article 5 of the EU AI Act, weapons
targeting, unconsented sensitive inference, spending past a principal's budget and stripping Larry's
authority, journal and receipt safeguards; they apply Canadian law. This is not an open source license.

## Try it

Add a route as above, then run `cargo run --locked --bin larry` in a folder. Type a task and press Enter.
Larry asks before each command; answer `y`, `a` (always) or `n`. The folder changes only after you say yes to
the final diff. `/help` lists the slash commands; Esc stops the running command; Ctrl-C quits.
`cargo run --locked --bin larry-demo` is the old JSON fixture driver: synthetic data, nothing runs (larry#147).
The checks a change must pass are in [AGENTS.md](AGENTS.md), under Gates.
