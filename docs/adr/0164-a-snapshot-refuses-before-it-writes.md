---
type: ADR
title: "ADR 0164: a snapshot refuses a file past its bound before it writes it"
description: Why the workspace copy judges its byte and depth bounds before a write, and why it no longer uses std::fs::copy.
resource: /docs/adr/0164-a-snapshot-refuses-before-it-writes.md
tags: [larry, adr, executor, workspace, bounds]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: sim_snapshot_faults red then green on the build box and a timed 512 MiB sparse file on aarch64 Linux, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#514, larry#243, ADR 0046, CWE-367, CWE-400]
---

# 0164: a snapshot refuses a file past its bound before it writes it

Status: accepted, 2026-11-28 (larry#514). Extends ADR 0046.

## Context

A snapshot copied each file whole with `std::fs::copy` and counted the bytes after. A 512 MiB
sparse file past the 256 MiB bound was written in full before the refusal. The directory
depth bound lived in the walk alone, so a git listing copied a path of any depth.

## Decision

- The size from the stat is compared with the bytes left before any write.
- The copy then reads at most one byte past what is left, so a file that grew after its stat
  is refused too. The permission bits come from the open file, and what opens must be a
  regular file, as `std::fs::copy` required.
- The depth of each entry is judged where it is copied, for both listings. A tracked file
  that is gone from disk is not counted.
- The link check of the directories above a path runs first, so no bound reads through a link.

Rejected: `std::fs::copy` after the stat check. A file that grew is still copied whole.
Rejected: a depth check in the git branch of the listing. It is a second copy of the rule
and it counts deleted files.

## Consequences

- Measured on aarch64 Linux, test profile, the 512 MiB sparse file: before, 1,048,576 output
  blocks and 0.26 to 0.37 s; after, 0 blocks and under 0.01 s. Peak RSS stays near 6 MiB.
- A 200 MiB file within the bound, 15 samples: `std::fs::copy` p50 76.4 ms, max 105.2 ms;
  the bounded copy p50 73.7 ms, max 126.6 ms. Peak RSS near 7 MiB for both.
- `std::fs::copy` clones a file on macOS (`clonefile`). The bounded copy writes the bytes.
  The macOS cost is NOT RUN.
- A link swapped in between the stat and the open is still followed, as before.
- Reverse if a macOS snapshot of a standard-bound folder costs a person visible time: clone
  there after the same checks, and judge the size of the clone.
- Falsifiers: `executor::workspace::snapshot::sim`, in `sim_snapshot_faults.rs`
  (`sim_a_file_past_the_byte_bound_is_never_written`,
  `sim_a_git_tracked_path_past_the_depth_bound_is_refused`,
  `sim_a_source_that_outgrows_its_stat_is_read_one_byte_past_at_most`,
  `sim_a_linked_directory_is_refused_before_its_file_is_judged_by_a_bound`).
