---
type: Changelog
title: Larry changelog
description: What each Larry release changes for a person, an embedder and an operator, newest first.
resource: /docs/changelog.md
tags: [larry, changelog, release]
generated: {by: claude-code, at: 2026-12-01}
verified: none
reviewed: {by: claude-code, method: git log v0.0.4..main and each PR's proof, 2026-12-04}
status: public-alpha
stale_after: 2027-03-01
sources: [larry#910, larry#744, larry#862, larry#861, larry#917, larry#886, larry#817, larry#867, larry#866, larry#871]
---

# Changelog

Newest first. Each entry says what you will notice, then where it came from.

## Unreleased: one installed program, one public set of commands

- `cargo install` builds only `larry`; `larry-demo`, `larry-local-ci`, `larry-rerank` and `larry eval` leave, the repository gates run as `cargo nextest` tests, and CI calls them. (Director 2026-12-02, #903, ADR 0260)
- New: `larry restore <backup>` puts a copy of `executor.db` back, with the log or rollback journal beside it (#1083), and a copy written over the live store is refused, so a key the backup lacks is not admitted again. `larry serve` reads its keys again by itself after a reload failed on a held store (#1085). The store moves to schema 25, which an older larry refuses. (#1052, ADR 0269)
- Fixed: a write, a patch, an export, a copy and a search no longer reach `.git` by another name a file system knows it by, such as `git~1`, `.git.` or one with an invisible character. A folder that holds such a file opens, the file is left out, and you are told. On macOS and Windows, `grep` and `glob` heed `.gitignore` in any letter case, as git does there. (#1071, ADR 0271, #1092)
- Changed: `larry serve` answers a body not sent as `application/json` with 415, so a web page cannot post a task; a verb a path does not take with 405 and `Allow`; `HEAD` as `GET`; and a body that breaks off with 400. A client that posts with no `Content-Type` must add one. (#1068, ADR 0228)
- On Windows larry opens its store: a state directory only you can open, from any shell of yours; a wider one is refused, and the message says how a new one takes its rows. Many opens at once work. `/export` writes there. A running `larry serve` sees key changes in seconds, and a closed console drains it. Commands are still refused. (#1068, #1091, #1093, logicalworks-crates#1443, ADR 0270 to 0275)

## 0.0.5 (2026-12-05): one crate, a serve door three times faster, the journal key kept

Install with `cargo +1.100.0 install lgwks_larry --version 0.0.5 --locked`; embed with `larry = { package = "lgwks_larry", version = "0.0.5" }`.

- One crate: `lgwks_larry` carries the runtime and the contracts as `larry::runtime` and `larry::contracts`; `lgwks_larry_runtime` and `lgwks_larry_contracts` stay at 0.0.4. (ADR 0253)
- Faster: `larry serve` reuses its store connections per store. 10,000 submits on 4 cores: p50 18.7 to 5.8 ms, p99 95 to 36 ms, wall 14.4 to 4.7 s, peak RSS 58 to 31 MiB. (#910, ADR 0252)
- Fixed: no confined command can read the host's journal key file: a key under a system root is refused before anything runs, and a `PATH` directory holding it grants nothing. (#744)
- Fixed: the runtime folds exactly the event its journal stored, and `Journal::record` returns that `&Event`, not `()`. (#862)
- Fixed: `RuntimeSettings::validate` refuses `max_runs_per_tick` past 65,536 by name; a zero tick, offline bound or budget still builds a paused, fenced or spend-nothing host. (#861)
- Contributors: `lgwks_deps` 9.1.1; `parking_lot` 0.12.5 leases connections, already in the lock (gap logicalworks-crates#1212).

## 0.0.4 (2026-12-02): checkpoints, a faster door, bounded questions and recovery

Install with `cargo +1.100.0 install lgwks_larry --version 0.0.4 --locked`; embed with `larry = { package = "lgwks_larry", version = "0.0.4" }`. No public item changed.

### New

- A session writes a checkpoint before every step: the steps that ran, its copy's base commit and
  tree, and its whole conversation with the pinned facts. `larry task` lists them; `larry task <id>`
  shows one. A `larry run` killed with SIGKILL keeps every step before the ask it was killed at.
  Each step costs one SQLite write (9.6 ms p50 at 1 MiB) and one `git write-tree` in the copy
  (27 ms p50 over 1,034 files). Resume from it is next: #887. (#886, ADR 0244)

### Fixed

- The runtime's one door admits a batch with one sync, not one per run: the 102,400-run file sim
  timed out at 300 s and now passes in 29.0 s. (#817, ADR 0246)
- A question expires within `question_horizon`: a question asking for a century was admitted
  before and is refused now. (#867, ADR 0245)
- A start recovers the journals tried fewest times first, counted in the executor ledger: 1,025
  journals that kept failing no longer starve a fresh leftover. (#866, ADR 0247)

### For contributors

- A governed Markdown line holds at most 400 characters. INVARIANTS.md and the ship checklist are
  indexes over parts under `docs/invariants/` and `docs/product/ship/`. (#871, ADR 0248)
- Code comments carry no excuse or dead reference; `tests/comment_voice.rs` refuses one. (#897)
- The longest tests start first, so the suite has no long tail: 104 s to 92 s on toronto. (#895)

## 0.0.3 (2026-12-01): Larry on crates.io, and embeddable

The first release on crates.io. The version restarts below 1.0 by the Director's order; it follows
the git tag `v0.2.0`.

### Install and embed

- `cargo +1.100.0 install lgwks_larry --version 0.0.3 --locked` installs `larry`, `larry-demo` and
  `larry-local-ci`. The binary names did not change.
- A Rust product embeds a session: `larry = { package = "lgwks_larry", version = "0.0.3" }`, one
  `Host` trait, one call to `larry::embed::run`. Read [Embed Larry](/docs/embedding.md). (#882, ADR 0241)
- The three packages are `lgwks_larry`, `lgwks_larry_contracts` and `lgwks_larry_runtime`. The
  library names stay `larry_demo`, `larry_contracts` and `larry_runtime`. (#884, ADR 0242)

### New

- `larry run <instruction>`: a session with no screen. One JSON line per event on stdout; answer each
  ask with `y` on stdin. The folder changes only on a `y` to the final change. Exit 0 only on
  `end_turn`. (#882)
- Replies stream. You see the model write before its step runs, in the terminal, over ACP as
  `agent_thought_chunk`, and over `larry run` as `drafted`. Each provider's prompt-cache hints go with
  the request. (#508, ADR 0239)
- A long command output is no longer lost. Larry shows the model the head and the tail, keeps the
  whole output (64 MiB per session) under a ref, and the new `read_output` tool reads any range of
  it. Compaction keeps a pinned block: files changed, the last passing check, open failures. (#272,
  ADR 0240)
- An `openai-responses` route takes native tool calls (`function_call` and `function_call_output`).
  All three provider kinds now take tool calls. (#714, ADR 0238)

### Measured

- A failing row in the middle of a long log: found in 3 of 3 live runs after #272, 0 of 3 before.
- `larry run` live against a 9router route: exit 0, 3 to 4 s, peak RSS 10.0 to 14.6 MiB.
- `lgwks_larry` from crates.io: installed into an empty root and drove a live session to `end_turn`.

### Fixed

- `sim_confine_macos_refuses_a_signal_outside_the_group` ran `/bin/yes`, which macOS 27 does not
  ship. It runs `/usr/bin/yes`.

### Upgrade notes

- Scripts that name the package (`-p larry-demo`, `-p larry-runtime`) now name `-p lgwks_larry` and
  `-p lgwks_larry_runtime`. Code that imports `larry_demo` changes nothing.
- The session offers six tools now: `shell`, `read`, `read_output`, `edit`, `apply_patch`, `done`.

### Known issues

- Alpha. No security guarantee. Interfaces and stored data change without notice.
- A stopped session cannot resume yet. Checkpoint and resume is #302 (#886, #887, #888).
  Unreleased: the checkpoint itself (#886).

## 0.2.0 (2026-11-29)

Git tag only. Install with `cargo +1.100.0 install --git https://github.com/Logical-Works-Inc/larry --tag v0.2.0 --locked`. The README install line names the pinned compiler (#858).
