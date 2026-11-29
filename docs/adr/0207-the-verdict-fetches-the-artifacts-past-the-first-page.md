---
type: ADR
title: "ADR 0207: Larry's mutation verdict fetches the artifacts past the first page"
description: Why larry mutants verdict asks gh for the artifacts a cut download left out, instead of the workflow paging the list itself.
resource: /docs/adr/0207-the-verdict-fetches-the-artifacts-past-the-first-page.md
tags: [larry, adr, ci, mutation]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the_verdict_fetches_the_artifacts_past_the_first_page red then green; gh run download of one second-page artifact of run 45502499188, 2026-11-29}
status: accepted
stale_after: 2027-05-29
sources: [larry#463, larry#462, actions/download-artifact v4.3.0, cli/cli ListArtifacts]
---

# 0207: The verdict fetches the artifacts past the first page

Status: accepted, 2026-11-29 (larry#463). Amends ADR 0098.

## Context

The verdict job downloads the judged run's artifacts with `actions/download-artifact`
v4.3.0, which lists one page of 100. The run for larry#462 (45502499188) uploaded 114: 56
shards on two architectures, the plan and the diff. The verdict saw 98 outcomes and refused
a run that had them all. ADR 0098 holds that the job's only input is data it reads.

## Decision

- When the download left at least 100 artifacts and the job names the run (`REPO` and
  `RUN_ID`), `larry mutants verdict` runs `gh run download --name` for each artifact the
  plan names and the download lacks, into the same directory. `gh` pages the artifact list.
- The plan is fetched first, because it sizes the shards. The shard cap bounds the names.
- `REPO` must be `owner/name` and `RUN_ID` digits before either reaches a command line.
- The same bounded reader reads what was fetched. An artifact that cannot be fetched is a
  typed refusal.
- Under 100 artifacts nothing is asked: a missing one is the run's own.

Rejected: paging in the workflow's download step, as larry#463 proposed. The Director
ordered no edit to the workflow files.

## Consequences

- The verdict is no longer a reader of files alone: on a full page it starts `gh`, which
  holds the job token (`actions: read`, `statuses: write`, `contents: read`).
- A `gh` call has no deadline of its own. The job's 20 minute timeout bounds it, and the
  shard cap bounds the calls at 193.
- The whole job is proven only after the merge, because `workflow_run` builds main.
- Reverse this when the workflow may be edited and its download step pages the list. Then
  `mutants::fetch` is deleted.
- Falsifier: `tests/mutants_paged_journey.rs`.
