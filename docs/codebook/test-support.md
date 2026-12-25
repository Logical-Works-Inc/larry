---
type: Codebook
title: Larry codebook, shared test support
description: The shared test support part of CODEBOOK.md.
resource: /docs/codebook/test-support.md
tags: [larry, codebook, modules]
generated: {by: claude-code, at: 2026-11-29}
verified: none
reviewed: {by: claude-code, method: rows moved unchanged from CODEBOOK.md, 2026-11-29}
status: public-alpha
stale_after: 2026-12-06
sources: [/CODEBOOK.md, larry#763]
---

# Larry codebook: shared test support

## Invariants the module map carries

- Shared test fixtures live in `tests/support`, `tests/sim_kit` and `tests/fence_kit`, each with a test that exercises every helper: `support/origin.rs` the journeys' origin repository and its one `git_command` builder that keeps every test git call off the host (larry#269), `support/ps.rs` the probe's `ps` RSS sample,
  - `support/mcp_task.rs` the operator session behind `larry_submit_task`, `support/larry_cli.rs` the `larry` child, `support/larry_guard.rs` the one guard every started `larry` is held by, killed and reaped on drop (larry#573), `support/stdin_feed.rs` the one stdin write that takes a broken pipe as the child having stopped reading,
  - included by `larry_cli.rs` (larry#444), `support/larry_child.rs` the long-running stdio child (`larry mcp`, `larry acp`), `support/serve_cli.rs` `larry serve`, `support/pki.rs` a throwaway authority and server certificate and `support/tls_client.rs` the TLS journeys' client (larry#505),
  - `support/route_cli.rs` `larry route` and its state directory, `support/route_key.rs` the key variable name a tenant's tag gives (larry#328), `support/exec_cli.rs` `larry exec`, `larry verify` and `larry key` with their sealed report, `support/held_group.rs` the held command a kill -9 leaves running and the ledger row count,
  - `support/read_grant.rs` the `PATH` that lets a confined command read its fixture's fifo (larry#498), `support/deadline.rs` one failure deadline and the event waits that use it (larry#268), `support/http_wire.rs` the bounded HTTP/1.1 framing of the mock,
  - `support/mock_model.rs` the seeded mock endpoint serving the chat, messages and responses paths with kind-shaped replies, recording each request's credential, `support/admitted.rs` the fixture identifier built from fixed bytes through the fallible constructor,
  - shared by the three packages' tests (larry#480), `support/json_at.rs` the one RFC 6901 pointer read whose missing member is a typed `Missing` (also included by path into `src/lib.rs` for the unit tests, larry#341), `support/acp_agent.rs` the `larry acp` driver, `support/sealed_report.rs` the sealed report's flags and denials,
  - `support/tree_digest.rs` the work tree's BLAKE3 digest a confinement journey compares (larry#324), `support/tui_queue.rs` the queue and `/stop` journeys included by `e2e_journey` to keep one PTY target (larry#262), `e2e_journey/probes.rs` the tree, text and process-group probes those journeys share (larry#795),
  - `support/scratch_base.rs` the one rule for where a test scratch sits and the ceiling on each test git call, taken by `support/temp_dir.rs` and `executor::sim_tree` (larry#595), a default Linux `/tmp` giving way to `/dev/shm` (larry#789),
  - `support/journal_key.rs` the journal key file beside each guarded state tree, named on every `larry` child through the one `keyed_command` call and removed when the `TempDir` or `Scratch` guard drops; the product's first start mints the key there owner-only, while in-crate sims keep fixed keys through `executor::sim_tree::key_file` (larry#913),
  - `support/mutants_case.rs` the honest judged-run tree and the library verdict both mutants journeys start from (larry#565, larry#903); the in-crate `sim_*` modules share the test-only `sim_error::SimError` (`src/sim_error.rs`), whose variants a caller can match; every seed sweep runs on the test-only `sim_lanes` (`src/sim_lanes.rs`,
  - also included by path into `tests/sim_exec_gate.rs` and `tests/sim_model_client.rs`): at most 8 scoped lanes (cap 16) for a sweep that waits, one lane for a CPU-bound one, contiguous chunks, outputs in seed order, a panicked lane named by `LaneError` (larry#246).
  - `support/governed_whole.rs` a governed document read whole: its index, then each part in path order, every continuation joined onto the line it continues (larry#871); also included by path into the governance unit tests.
  - `support/wide_lane.rs` the 96-shard settings whose artifacts pass one download page, shared by the paged and lying-`gh` journeys (larry#944, ADR 0207), and `support/plan_lane.rs` the lane's plan and shard steps run against a stand-in `cargo` and `git`.
  - `support/os_names.rs` the symbolic link, the junction, the file name no text holds and the file held shut, each in the way of the system it runs on, and `support/rust_files.rs` every source file and its path as the documents spell it (larry#1068);
  - `support/gate_reader.rs` which tests the source holds for a system, by its `mod`s, `include!`s and `cfg`s, mounted by every binary that holds tests and checked there against what it lists;
  - `support/host_stop.rs` tells a started host to stop: `kill` on Unix, and Ctrl-Break or a closed console through PowerShell on Windows (larry#1091, ADR 0275); `support/system_env.rs` hands a child with a cleared environment what Windows itself needs.
  - `tests/windows_gates.rs` reads which tests a `cfg` keeps from Windows and holds `tests/windows_gates.txt` to it, both ways; `tests/it_root.rs` and `tests/workflow_promises.rs` ask it what this system leaves out (ADR 0273).
