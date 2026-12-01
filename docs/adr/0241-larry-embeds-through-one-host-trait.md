---
type: ADR
title: "ADR 0241: Larry embeds through one host trait"
description: Why another product runs a Larry session through embed::run and a small Host trait, and why larry run is its shell door.
resource: /docs/adr/0241-larry-embeds-through-one-host-trait.md
tags: [larry, adr, embed, session]
generated: {by: claude-code, at: 2026-12-01}
verified: {by: claude-code, method: the adapter sim and the larry run journeys red then green, 2026-12-01}
status: accepted
stale_after: 2027-06-01
sources: [larry#882, ADR 0035, ADR 0182, ADR 0239, "https://jsonlines.org/"]
---

# 0241: Larry embeds through one host trait

Status: accepted, 2026-12-01 (larry#882).

## Context

The Director wants Larry embedded in moo (2026-12-01). Every way into a session was private
to the crate: `run_session` and its `Observer`. Another product could only start `larry acp`
and frame JSON-RPC over stdio for a call it could make in-process.

## Decision

- `larry_demo::embed` is public. `Host` has four methods: `approve` (a step runs only on
  `true`), `event` (each `Event`), `apply` (the folder changes only on `true`) and `cancelled`.
- `run(instruction, cwd, settings, host)` runs the session in the confined copy of the folder
  (ADR 0182) under the tenant door. It returns an `Outcome`: the stop's ACP name, the refusal
  reason and the sealed report. A refusal before the run is the typed `ExecError`.
- A private adapter turns the host into the crate's observer. The diff it keeps for the
  hand-off is at most 1 MiB.
- `larry run <instruction>` is built only on `embed`. It prints one JSON line per event and
  reads each ask as one stdin line: `y` or `yes` runs, anything else or end of input declines.
  The sealed report is the last line. The exit is 0 only on `end_turn`.
- The published package is `lgwks_larry`; its library keeps the name `larry_demo`, so a
  consumer writes `larry = { package = "lgwks_larry", version = "0.0.3" }` and `larry::embed`.

## Consequences

- moo embeds a session with one trait and one call, and the session's internals can change
  without breaking it.
- A shell or another language drives the same session through `larry run` with no protocol.

## Rejected

- Making `Observer`, `Approval` and `run_session` public as they are: every change to the
  session's internals would break moo.
- ACP over stdio as the only door: moo would frame JSON-RPC for an in-process call.
- Renaming the library to `lgwks_larry`: every binary and test names `larry_demo`, and a
  consumer's dependency rename gives the same name at no cost.

## Falsifiers

- `embed::sim` (`sim_the_adapter_hands_the_host_every_call_in_order`, `a_cancel_is_the_hosts`).
- `run_cli::sim` in the `larry` binary (`sim_run_cli_each_ask_runs_only_on_its_yes_line`,
  `a_long_answer_declines`, `a_broken_stdout_declines_every_ask`, `each_event_is_one_named_line`).
- `tests/acp_harbor_journey/headless_run.rs`
  (`a_headless_run_asks_each_step_on_stdin_and_hands_the_change_back`,
  `end_of_input_declines_and_discards`, `three_unreadable_replies_end_as_a_refusal_with_its_reason`,
  `an_empty_instruction_is_refused_before_the_model`).
