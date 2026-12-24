---
type: ADR
title: "ADR 0272: Windows commands run in the process security environment"
description: Which sandbox confines a command on Windows, what was measured of it with real tools, what that asks of the design, and what would change the choice.
resource: /docs/adr/0272-windows-commands-run-in-the-process-security-environment.md
tags: [larry, adr, windows, confinement, sandbox, measurement]
generated: {by: claude-code, at: 2026-12-24}
verified: {by: claude-code, method: "windows-sandbox-probe.yml run 51590105042 on windows-11-arm, ARM64 build 26200.10251, elevated account, wxc-exec 1.3.0; Larry's own code confined nothing, 2026-12-24"}
status: proposed
stale_after: 2027-06-24
sources: [larry#1068, larry#962, ADR 0046, ADR 0182, ADR 0270, "https://github.com/Logical-Works-Inc/larry/actions/runs/51590105042", "https://github.com/Logical-Works-Inc/larry/actions/runs/51587210767", "https://github.com/microsoft/mxc"]
---

# 0272: Windows commands run in the process security environment

Status: proposed, 2026-12-24 (larry#1068, first stage). ADR 0270 stands: Larry still refuses every
command on Windows. This picks the confinement that must be built before that is lifted.

## Context

A command must run confined with no prompt or elevation of its own, no administrator rights in normal
use, no VM or container each, and little added latency. Windows 11 has a sandbox made by one call,
`CreateProcessSecurityEnvironment` in `processmodel.dll`. `.github/workflows/windows-sandbox-probe.yml`
asks it these questions with real tools. It starts only by hand.

## Decision

- A model's command on Windows runs in the process security environment, or it is refused.
- Minimum: Windows 11 24H2 build 26100.9278 or 25H2 build 26200.9278 (DOC, MXC 1.3.0's support table;
  only 26200.10251 was tried). Larry asks for the API itself, since a build number does not prove it:
  Server 2025 build 26100.34034 lacks it. Without it the refusal is typed and names the update.
- Larry calls the API through an estate crate; its own code stays free of `unsafe`. Microsoft's `wxc-exec` is a test tool and ships in nothing.

## Measured

Run 51590105042, the last of seven: Windows 11 Enterprise 25H2 ARM64, build 26200.10251, image
`windows-11-vs2026-arm64` 20261213.244.1, an **elevated** administrator, `wxc-exec` 1.3.0. Reads were
granted to Windows, Program Files and a copy of the Rust toolchain, writes to a tree and a scratch directory.

| Question | Label | Result |
|---|---|---|
| The API is exported; MXC reports it can enforce the policy | MEASURED | yes |
| `cmd`, Windows PowerShell, `node --version` 24.24.0, `npm --version` 11.21.3 | MEASURED | run |
| `git status`, `git commit` | MEASURED | work, with the folders above the tree listable |
| `cargo run` of a tiny crate, given the linker's path and `LIB` | MEASURED | works |
| The same, left to find the linker itself | MEASURED | fails: `link.exe` not found |
| Git for Windows' `sh` | MEASURED | fails: MSYS may not create its object in `\BaseNamedObjects` |
| A file in the profile or a private directory; a value in HKCU, also by its SID | MEASURED | unreadable |
| The runner's environment | MEASURED | does not reach the command |
| Writes to the tree and scratch; to 11 places outside them | MEASURED | land; all refused |
| Outbound TCP over IPv4, a DNS lookup, a listener on 127.0.0.1 | MEASURED | closed |
| Children 15 s after the launcher alone is killed | MEASURED | 0 of 2 left |
| Added time of `cmd`, 200 launches, start to exit | MEASURED | p50 72.0, p95 75.6, p99 84.3 ms; over all seven runs p50 42.2 to 80.3, p95 45.2 to 90.2, p99 47.3 to 153.2 |
| Windows PowerShell and `Write-Output`, 4 starts, the machine's module path (about 250 modules) | MEASURED | 22.2 to 22.3 s inside, 22.1 to 23.5 s outside |
| The same, `$env:PSModulePath` set to the system's own modules inside the command | MEASURED | 517 to 538 ms inside, 394 to 448 ms outside |
| With that path, an unknown command; file cmdlets and a missing program (run 51587210767) | MEASURED, outside only | 1.8 to 1.9 s; 1.9 to 10.0 s |
| `windows-latest`, Server 2025 x64 build 26100.34034 (first run) | MEASURED | no API, nothing starts |
| A standard account; x64 Windows 11; any other build or image | NOT RUN | |
| UDP, IPv6, named pipes; the API without the test tool | NOT RUN | |

The added time includes the test tool's own start, p50 32.8 ms by its dry run. What Larry will add
is UNKNOWN until it calls the API itself.

## Consequences for the design

- Let a command **list** each folder above its tree, up to the drive. The first run did not, and git
  ended with "Unable to read current working directory". The names in those folders are then visible
  to the command; their contents are not granted.
- Set `TEMP` and `TMP` again inside the sandbox. Windows points them at a package folder that does not
  exist; the second run's linker failed there (`LNK1104`) and the third, with both set, linked.
- The shell is PowerShell or `cmd`, not `sh`. Every PowerShell command first sets
  `$env:PSModulePath = $PSHOME + '\Modules'`. Without it the first cmdlet reads every module on the
  machine, as a clean environment has no cache of them. An environment variable does not help:
  PowerShell adds the machine's path to it.
- Give cargo the linker's path and `LIB`, found outside the sandbox.
- The same line keeps PowerShell's module cache out of the tree: with it nothing was left, without it
  `Microsoft/Windows/PowerShell/ModuleAnalysisCache` was. The sandbox points `LOCALAPPDATA` at a folder
  that does not exist, and PowerShell then writes below the working directory.
- Warm PowerShell's other modules or measure them inside before promising a time for a real script.
- Test confinement on `windows-11-arm`. `windows-latest` can test only the refusal.
- Before the refusal is lifted: a standard account, x64 Windows 11 and every NOT RUN door above.

## Rejected

- An unconfined run, or a prompt for each command, where the API is missing: ADR 0270 and the rule above.
- A VM, Windows Sandbox or a container for each command: the rule above. None was measured.
- A helper or a second account that an administrator sets up: rights Larry must not need.
- Shipping `wxc-exec`: a process more per command, and its release build sends Microsoft events that
  no setting turns off (DOC, MXC's telemetry page).
- Making the system drive's root listable too: neither `sh` nor the linker search passed with it.

## What would change this

- A standard account cannot make the environment, or needs a prompt to.
- x64 Windows 11 gives another answer to a row above, or a NOT RUN door is open.
- Called through the estate crate, the API adds more than the p50 of 42 to 80 ms measured here with the tool.
- Microsoft withdraws the API, or changes it so that a row above no longer holds.
