---
type: ADR
title: "ADR 0167: the model sees the head and the tail"
description: "A session shows its model the first 2 KiB and the last 6 KiB of each command stream, with the count cut between them."
resource: /docs/adr/0167-the-model-sees-the-head-and-the-tail.md
tags: [larry, adr, executor, session]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: lgwks-box cargo nextest run, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#512, larry#475, larry#206, larry#93, /docs/adr/0151-no-egress-no-secret.md]
---

## Status

Accepted. Number 0167: `main` holds up to 0162, and open pull requests hold
0163 and 0164, three of them 0164.

## Context

A session showed its model, and kept in its report, the first 4,096 bytes of
each stream. A compiler and a test run print their verdict last, so a long
failure reached the model with no error in it, and the model guessed.

## Decision

Each stream keeps its first 2,048 and last 6,144 bytes on character
boundaries, with one mark, `… N bytes cut …`, where the middle was. N counts
every byte of the stream that is not shown, the capture's own dropped bytes
among them. `executor::run::cut` is the one owner of the cut: the capture's
512 KiB head and tail (larry#206) use the same mark. Masking (ADR 0151) still
runs on the whole capture before the cut. A file read keeps its first 4 KiB
(ADR 0136).

The tail gets three quarters of the bytes because the error is there. The head
still shows what ran and its first warning.

## Consequences

Measured on the build box: for 1 MiB of output and then an error line, the
model's message held 4,096 bytes and no error before, and the error with the
exact count after. One observation can now hold 16 KiB of stream text in place
of 8 KiB, so a long session compacts sooner (ADR 0044). The capture's memory
bound is unchanged.

Rejected: a larger head-only bound, which any longer output still passes.
Rejected: the same 4 KiB split between both ends, which leaves 3 KiB of tail,
under one long compiler diagnostic. Rejected: the whole stream to the model,
which has no bound.

`larry eval` showing a higher cost per accepted task at these sizes than at a
4 KiB budget, with no gain in acceptance, reverses the 8 KiB figure.
