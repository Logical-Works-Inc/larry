---
type: ADR
title: "ADR 0272: Windows commands run in the process security environment"
description: Which sandbox confines a command on Windows, what was measured of it with real tools and by calling it directly, what that asks of the design, and what would change the choice.
resource: /docs/adr/0272-windows-commands-run-in-the-process-security-environment.md
tags: [larry, adr, windows, confinement, sandbox, measurement]
generated: {by: claude-code, at: 2026-12-24}
verified: {by: claude-code, method: "windows-sandbox-probe.yml on windows-11-arm, ARM64 build 26200.10251: run 51590105042 with wxc-exec 1.3.0, elevated; runs 51617483258 and 51620058670 calling the API, elevated and standard; Larry's own code confined nothing, 2026-12-24"}
status: proposed
stale_after: 2027-06-24
sources: [larry#1068, larry#962, ADR 0046, ADR 0182, ADR 0270, "https://github.com/Logical-Works-Inc/larry/actions/runs/51590105042", "https://github.com/Logical-Works-Inc/larry/actions/runs/51587210767", "https://github.com/Logical-Works-Inc/larry/actions/runs/51617483258", "https://github.com/Logical-Works-Inc/larry/actions/runs/51620058670", "https://github.com/microsoft/mxc"]
---

# 0272: Windows commands run in the process security environment

Status: proposed, 2026-12-24 (larry#1068, three rounds of measurement). ADR 0270 stands: Larry still
refuses every command on Windows. This picks the confinement that must be built before that is lifted.

## Context

A command must run confined with no prompt or elevation of its own, no administrator rights in normal
use, no VM or container each, and little added latency. Windows 11 has a sandbox made by one call,
`CreateProcessSecurityEnvironment` in `processmodel.dll`. `.github/workflows/windows-sandbox-probe.yml`
asks it these questions, in one job with real tools and in one by calling the API. It starts only by hand.

## Decision

- A model's command on Windows runs in the process security environment, or it is refused.
- Minimum: Windows 11 24H2 build 26100.9278 or 25H2 build 26200.9278 (DOC, MXC 1.3.0's support table;
  only 26200.10251 was tried). Larry asks for the API itself, since a build number does not prove it:
  Server 2025 build 26100.34034 lacks it. Without it the refusal is typed and names the update.
- Larry calls the API through an estate crate; its own code stays free of `unsafe`. Microsoft's `wxc-exec` is a test tool and ships in nothing.

## Measured with real tools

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
| Added time of `cmd`, 200 launches, start to exit, the test tool's own start included (p50 32.8 ms by its dry run) | MEASURED | p50 72.0, p95 75.6, p99 84.3 ms; over all seven runs p50 42.2 to 80.3, p95 45.2 to 90.2, p99 47.3 to 153.2 |
| Windows PowerShell and `Write-Output`, 4 starts, the machine's module path (about 250 modules) | MEASURED | 22.2 to 22.3 s inside, 22.1 to 23.5 s outside |
| The same, `$env:PSModulePath` set to the system's own modules inside the command | MEASURED | 517 to 538 ms inside, 394 to 448 ms outside |
| With that path, an unknown command; file cmdlets and a missing program (run 51587210767) | MEASURED, outside only | 1.8 to 1.9 s; 1.9 to 10.0 s |
| `windows-latest`, Server 2025 x64 build 26100.34034 (first run) | MEASURED | no API, nothing starts |

## Measured by calling the API

[Run 51617483258](https://github.com/Logical-Works-Inc/larry/actions/runs/51617483258), the same Windows
build, no test tool. Every row is MEASURED. E is the elevated account below `D:\a\_temp`; S is a standard
account made for the run, below its own `AppData\Local`. A row that names neither is E and did not run as S. Run 51620058670 asked it all again and added the rows on drives.

| Question | Result |
|---|---|
| The job named in the creation call (`JOB_LIST`) beside the environment | ignored without an error: the child is confined and in no such job |
| Left after 75 launcher deaths each (59 had reported a child): right after creation, while it is suspended, at varied moments; counted within 6 s | terminate-on-close flag and assigned job: 0 (S: 0 after 40); flag alone: 0; job alone: 17 suspended children that never ran; launcher itself in a job: 0 |
| A background child; breaking away from the job; starting a process through WMI | the job holds it, and closing the environment ends it; refused; refused |
| Listing a folder | also lists every folder below it that was tried; with nothing listed no name shows |
| The secret in the state directory, another task's file | unreadable in all seven layouts, E and S |
| Git works and the state directory's names are hidden, E | only with the state beside the workspaces and denied, every folder above the tree listed; the names of other tasks show |
| The same, S | in five of seven, one of them with nothing listed; not in the two that list the state directory undenied |
| Git with nothing listed, E and S each on both drives, state above or beside | works on `C:`, in and outside `C:\Users`; fails below `D:\a\_temp` |
| `TEMP`, `TMP`, `LOCALAPPDATA` | all three rewritten; the `TEMP` folder does not exist |
| Outbound TCP over IPv4, a DNS lookup, TCP and UDP to listeners on 127.0.0.1 and `::1`, named pipes, one open to Everyone | closed |
| Outbound UDP over IPv4 | the send is accepted and no reply comes; whether the datagram leaves is UNKNOWN |
| A standard account makes the environment and launches | yes, no prompt |
| Added to a plain start of `cmd` in a job, 200 launches | p50 in the two runs, E: one environment reused 6.5 and 6.1 ms, a new one each time 29.2 and 29.1 ms; S: reused 8.6 and 7.2 ms, new 31.3 and 29.7 ms; the tails differ too much between the runs to state |
| Left behind by the 263 AppContainers the script saw | at least two `sandbox.{guid}` folders in the scratch directory; no AppContainer mapping |

The added times are differences of medians. NOT RUN: x64 Windows 11, any other build or image; IPv6 to the internet (the runner has none); node, npm, cargo and PowerShell with nothing listed;
the network, pipes, breakaway, WMI, `TEMP` and leftovers as S. UNKNOWN: what makes `D:\a\_temp` differ; the account does not.

## Consequences for the design

- Set the terminate-on-close flag, start the command suspended, assign it to a kill-on-close job, check
  `TokenIsAppContainer` and `IsProcessInJob`, then resume it. Do not name the job in the creation call; name the handles the child inherits, or others leak.
- Reuse an environment for commands with the same policy: a new one costs about 23 ms more at p50.
- List nothing where the tools work without it, measured for git and `cmd` on `C:` only: Larry tries git at setup and does not
  infer it from the drive. Listing is recursive, so a listed drive root would show the names on the whole drive, except below a denied folder with no listed or granted one inside.
- Keep the state directory beside the workspaces and deny it: it passed for both accounts.
- Set `TEMP` and `TMP` again inside the sandbox. Windows points them at a package folder that does not
  exist; the linker failed there in the second run with the test tool (`LNK1104`) and linked in its third, with both set. Remove its folders with the scratch directory.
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
- Before the refusal is lifted: x64 Windows 11 and every NOT RUN and UNKNOWN above.

## Rejected

- An unconfined run, or a prompt for each command, where the API is missing: ADR 0270 and the rule above.
- A VM, Windows Sandbox or a container for each command: the rule above. None was measured.
- A helper or a second account that an administrator sets up: rights Larry must not need.
- Shipping `wxc-exec`: a process more per command, and its release build sends Microsoft events that
  no setting turns off (DOC, MXC's telemetry page).
- Making the system drive's root listable too: neither `sh` nor the linker search passed with it.

## What would change this

- x64 Windows 11 gives another answer to a row above, or a NOT RUN door is open.
- Called through the estate crate, a reused environment adds clearly more than the p50 of 6.1 to 8.6 ms measured here.
- Microsoft withdraws the API, or changes it so that a row above no longer holds.
