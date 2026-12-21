---
type: ADR
title: "ADR 0232: code mode interprets a pinned QuickJS module in wasmi"
description: Which engine runs a program the model wrote, the bounds on it, and the measurement that would change the engine.
resource: /docs/adr/0232-the-code-mode-engine.md
tags: [larry, adr, executor, code-mode, sandbox]
generated: {by: claude-code, at: 2026-11-29}
verified: none
reviewed: {by: claude-code, method: the sandbox sim red then green; focused tests and every number below on the Oracle build box, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#828, larry#825, logicalworks-crates#1183, https://github.com/quickjs-ng/quickjs/releases/tag/v0.18.0]
---

# 0232: the code mode engine

Status: accepted, 2026-11-29 (larry#828, part of larry#825).

## Context

Code mode runs a program the model wrote. The program is hostile until shown otherwise. Each bound
must hold from outside it: no engine feature the program can outlive. It runs inside the `larry`
binary, with no second process.

## Decision

- The engine is the quickjs-ng v0.18.0 `qjs-wasi.wasm` release, interpreted by `wasmi` 2.0.4.
  The module is vendored zstd-compressed (461 KB for 1,571,399 bytes) and unpacked by `ruzstd`;
  a test holds its BLAKE3.
- Its WASI imports are its only capabilities. Standard input and output carry the program, each
  call and each reply. No descriptor is preopened, and every other import answers `EBADF`.
- The clock is frozen at a time the session seed draws in the year 2000. `Math.random` follows it.
- One run is one interpreter store. Nothing of one run is left for the next.
- A tool call pauses the interpreter, is answered by the caller's `CodeTools` and resumes it.

## Bounds

Each is a hard stop with `{"event":"code_bound","bound":...,"limit":...}`. Finished calls stay.

| Bound | Default | How it is held |
|---|---|---|
| wall | 30 s | the given clock, read each 10,000,000 fuel and after each call |
| fuel | 2^37 | `wasmi` fuel; the same program stops at the same place on every host |
| memory | 64 MiB | the store limiter refuses linear memory growth and traps |
| output | 256 KiB | every byte written, judged before the host keeps it |
| calls | 256 | judged before the call reaches a tool |
| depth | 1,024 | the interpreter's call depth |
| program | 64 KiB | judged before anything runs |

Fuel is not an instruction count (MEASURED): `return 1+1` spends 20,739,580 units, one empty `let`
loop pass about 171,000, and a bytecode loop spends about 83 G units a second where a long built-in
spends about 720 M. So 2^37 ends a bytecode loop in about 1.7 s, well inside the 30 s wall, and
wall time ends a long built-in.

## Measured

MEASURED on the Oracle box (aarch64, 4 cores, load 9 to 29, rustc 1.100.0). Crates are added
packages, `cargo tree -e normal,build`. Cold build is over an empty crate, median of 3 where no
run count is given. Start is `return 1+1`.

| Engine | Crates | Cold build | Release bytes | Start p50/p95/p99 | Calls p50/p95/p99 |
|---|---|---|---|---|---|
| wasmi + QuickJS module, with ruzstd | 9 + 1 | 45.3 s + 2.3 s | 2,871,312 | 135/187/198 ms (process, n=200) | 256: 289/393/446 ms (process, n=200) |
| wasmtime 51 + the same module | 111 | 296.9 s (1 run) | 12,576,424 | 1,838/2,175/2,263 ms (CLI, JIT, n=30) | not run |
| rquickjs 0.15.0 | 10 | 26.4 s (1 run) | about 1.5 MB | 0.14/1.2/3.2 ms (in process) | 1,000: 0.64/3.6/3.7 ms |
| boa_engine 0.22.0 | 158 | 140.3 s (1 run) | 7,541,720 | 0.17/1.6/4.5 ms (in process) | 1,000: 0.67/2.1/2.1 ms |

- The binary-size probe is a program that loads a module (wasmi, wasmtime) or runs the 1,000 calls
  (rquickjs, boa); a hello program is 332,400 bytes.
- Peak RSS of one `larry code` run: 17 MiB; 100 at once, each its own process, 17 MiB each and
  9.4 s for all. A 1,000,000-pass loop takes 3.9 s (test profile, dependencies at opt-level 2);
  wasmtime takes about 0.7 s after its compile and 0.18 s precompiled; native QuickJS runs three
  million passes in 0.18 s.

## Rejected

- `rquickjs` (QuickJS compiled into the binary): its interrupt does not reach long built-ins. With
  a 200 ms deadline `join`, `reverse`, `toString`, `copyWithin`, `unshift` and `splice` on a sparse
  array ran 5 to 10 s, and `join` at length 2^32-1 past 60 s. A deadline there is not a bound.
- `boa_engine`: a program that grows memory aborted the whole process.
- `wasmtime`: faster code, but each process compiles the module (1.8 s to start, 73 MiB RSS), and
  loading precompiled code is `unsafe`, which this workspace forbids. 111 crates, 297 s cold.
- Node or Deno as a subprocess: a second process and a runtime the person must install, with its
  own file and network access to take away.

## Consequences

- A program that spends its time in tool calls pays about 0.6 ms a call and the 135 ms start.
- A program that computes in JavaScript is about 20 times slower than under a compiler.
- Reverse to `wasmtime` when the part 4 journey (larry#831) shows a program's own interpreter time,
  tool waits out, past 1 s at p95, or when `wasmtime` loads precompiled code without `unsafe`.
- Reverse to a native engine when its interrupt ends each built-in above within 1 s of a deadline.
- AGENTS.md names Nova as the owner of sandboxed code execution. This sandbox is Larry's until Nova runs
  untrusted code in-process (logicalworks-crates#846, #1183), and it moves there then.

## Falsifiers

- `tests/sim_code_sandbox.rs`: `sim_code_sandbox_holds_every_bound_for_every_tenant`, with the wall,
  size, replay, tenant and never-ending sims beside it.
- `tests/code_journey.rs`: `larry code` through the shipped binary.
- `executor::code::tests::the_embedded_module_is_the_pinned_release`.

## Not in this part

The tool declaration (larry#829), the gate, fence, journal and receipt (larry#830) and the journey
and benchmark with 1,000 sandboxes (larry#831).
