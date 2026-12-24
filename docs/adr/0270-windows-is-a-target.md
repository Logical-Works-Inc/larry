---
type: ADR
title: "ADR 0270: Windows is a target"
description: Why Larry builds for Windows before any command runs there, what is refused on Windows today, and why nothing opens it.
resource: /docs/adr/0270-windows-is-a-target.md
tags: [larry, adr, windows, platform, confinement]
generated: {by: claude-code, at: 2026-12-24}
verified: none
reviewed: {by: claude-code, method: clippy on the library and the binary for x86_64-pc-windows-gnu from Linux and the Windows answers run on Linux; nothing ran on Windows, 2026-12-24}
status: accepted
stale_after: 2027-06-24
sources: [larry#962, larry#1068, ADR 0046, ADR 0048, ADR 0133, ADR 0182, "https://learn.microsoft.com/windows/win32/fileio/naming-a-file"]
---

# 0270: Windows is a target

Status: accepted, 2026-12-24 (larry#962, stage 1). The owner decided that Larry supports Linux,
macOS and Windows.

## Context

The executor refused to compile off Unix: a command runs in a process group that a timeout or a
cancel kills whole, behind a kernel confinement (ADR 0046, ADR 0182), with its state in directories
their owner alone reads. Windows has other means to each end (job objects, AppContainer, access
control lists), and Larry has built none of them. Until the crate compiles there, no part of that
work can be written, checked or kept from rotting.

## Decision

- The library and the binary build for Windows, with every lint an error, on each pull request.
  A target that is neither Unix nor Windows still does not build.
- Nothing starts there yet. Each of these is a typed refusal:
  - the state directory and its store, so every task, session, route and key: no owner-only mode;
  - a task or a session's command, a clone and an MCP server: no confinement and no group;
  - `larry model`, which opens no store: refused before its key is read;
  - `/export`: no held directory descriptor to write through (ADR 0133).
- No setting opens it. `LARRY_EXEC_OPEN=1` is refused by name, no file or cgroup proves a
  container, and a task is refused whatever its settings say. An unconfined run is never the
  fallback for a confinement that is not there.
- The Unix command path is compiled for Unix alone. A small module takes its place on Windows,
  and holds no code that starts a program.
- What Windows decides differently takes the platform, or the way it spells a path, as an argument,
  so Linux and macOS tests hold the Windows answer: the refusals above, variable names that fold
  case, and a hidden directory found in each of its spellings.
- The person's home is `HOME`, else `USERPROFILE`, an empty one unset: one value for the
  settings, the redactor, the frame, the key file and the directory a listed MCP server starts in.

## Consequences

- `larry exec` opens its store while it loads its settings, so on Windows the first refusal it
  prints is the state directory's. What holds is that it comes before the clone, a command or the
  model.
- `larry help`, `larry code` (a sandbox with no effects) and `larry verify` with its key in the
  environment are not refused. The README does not claim Windows.
- The CI job proves that the crate builds, that the binary starts and that a task is refused. It ran
  no test at first; ADR 0273 runs the suite there, but for one checked list.
- `crossterm` takes its `windows` feature, two crates that only a Windows build compiles.
- Larry's own confinement, process group and owner-only state on Windows each need their own
  decision before a refusal here is lifted (larry#1068). The confinement's is ADR 0272.

## Rejected

- Running commands unconfined, or with the operator's opt-out, until a confinement exists: the
  repository's own code would do whatever the person can.
- A build with the executor left out: the session, the gate and the frame all reach it, and a
  second shape of the crate would be tested by nobody.
- Taking a container's marker as proof there, as on Linux: any user may make the file.
