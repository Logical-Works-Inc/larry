---
type: ADR
title: "ADR 0267: a ranged read and a native search"
description: Why a session reads a numbered window of a file and searches the folder with grep and glob through held directory descriptors, deterministic and bounded.
resource: /docs/adr/0267-a-ranged-read-and-a-native-search.md
tags: [larry, adr, session, search]
generated: {by: claude-code, at: 2026-12-12}
verified: none
reviewed: {by: claude-code, method: the search, reply and session sims red then green, 2026-12-12}
status: accepted
stale_after: 2027-06-12
sources: [larry#948, larry#255, larry#586, larry#272, ADR 0240, "https://github.com/openai/codex", "https://github.com/sst/opencode", "https://github.com/google-gemini/gemini-cli", "https://cwe.mitre.org/data/definitions/1333.html", "https://cwe.mitre.org/data/definitions/59.html"]
---

# 0267: a ranged read and a native search

Status: accepted, 2026-12-12 (larry#948), under the Director's order of that day to work the
largest issues and beat Codex and opencode rather than match them.

## Context

A `read` showed the first 4 KiB of a file and nothing past it (larry#586), so line 400 of a 30 KiB
file cost a `sed -n` shell command: a process and a question to the person. Every search was a
shell `grep`, `rg` or `find`, cut like a build log. Read 2026-12-12: opencode reads by `offset`
and `limit` and searches with ripgrep, which returns in walk order (two runs can differ) and with
`--hidden` shows a `.env` no ignore file names; gemini-cli's `glob` and `ls` have no cap, its
cut flag fires at exactly the cap, and its `exclude_pattern` is a JS RegExp a catastrophic
pattern can hang; Codex has neither tool and shells out.

## Decision

- `read {path, offset?, limit?}` shows at most 2,000 lines and 16 KiB, numbered `{n:>6}\t`, from a
  1-based line or, negative, from the end. The heading names the whole file's digest and bytes,
  the lines shown of how many, and the next offset when it stopped early. A line past 2,000 bytes
  is cut at a character boundary and marked with its length. The file is redacted whole first;
  masking keeps line ends, so numbers hold.
- `grep {pattern, path?, include?, ignore_case?}` and `glob {pattern, path?}` walk the tree through
  held directory descriptors (`fs::capability::Dir`, `openat` with `O_NOFOLLOW`): a symlink is
  counted, never followed, `.git` is never entered by any name (ADR 0271), and the root's `.git/info/exclude` and every
  `.gitignore` from the root down hold, last rule winning, as git reads them: escapes, POSIX classes,
  `**` in a name, and `X/**` matching only what is beneath X. On Windows and macOS a rule holds in any
  ASCII letter case, as `git init` sets `core.ignorecase` there; on Linux case counts (larry#1092). A rule holds only beneath its own
  directory, so one package's rules never crowd out a sibling's. Rules are bounded (256 bytes each,
  512 and 16 KiB in force, 64 KiB of a file read), a rule is tried only on paths that carry its
  literal ends, and matching work past a bound stops the walk, named; each rule passed over is
  counted in the answer. A cancel is seen at every entry. Nested repositories are walked, as ripgrep does; `core.excludesFile` lives
  outside the folder and is not read. A start that names a file searches it, ignored or not, and may
  lead with `./`. A glob pattern, and a grep's `include`, are read beneath the start.
- The regex is `lgwks_std::pattern` (linear time) with its pattern, compiled size and nesting
  bounded, matched per line. Each file is redacted before it is matched, so a pattern cannot probe
  for a secret the redactor knows, and the answer is masked again, so a token-shaped file name is
  too. A file with a NUL in its first 8 KiB, not UTF-8, or past 256 KiB (the read's own bound, so
  every line shown can be read) is passed over and counted. A path's control characters are
  escaped, so a name with a line end forges no row. A cancel stops a walk or a grep and is named.
- Results are sorted by path, then line. Totals are exact: what is shown is the first lines in
  that order, at most 100 lines or 200 paths in 16 KiB, and the files not shown are named with
  their counts. Every bound that stops a walk (50,000 entries, 64 levels, 64 MiB read) is named.
- Each search is one `file.read` effect the person approves and counts as a read. The sealed report
  keeps its pattern and counts, never a matched line.

## Consequences

- A session reads any window of a 256 KiB file in one step with no process, and finds a symbol
  with no shell command. One tree gives one answer, so a seed replays a session's searches.

## Rejected

- Ripgrep as a child process: a binary the host may lack, a second walker with its own link and
  ignore rules, and results in thread order.
- Sorting by modification time: a clock reading in the answer, so the same tree answers differently.
- A loop that steps to a character boundary or pops rules one at a time: a mutant of its test spins
  forever, so the code uses `floor_char_boundary`, `split_off` and table lookups (183 mutants, none hang).
- Matching the raw file and masking the shown line: the match itself tells the model a secret's
  characters one pattern at a time.

## Falsifiers

- `executor::search::sim` (`sim_read_windows_tile_the_file_by_their_next_offsets`,
  `sim_the_walk_keeps_what_git_keeps_and_follows_no_link`, whose oracle is `git ls-files --others
  --exclude-standard`, `sim_grep_and_glob_equal_brute_force_and_replay_byte_for_byte`,
  `a_hostile_pattern_returns_or_is_refused_by_type`, `a_known_secret_is_masked_in_a_grep_and_cannot_be_probed`).
- `executor::search_walk::sim` (rules scoped and counted at their bounds, a cancel named, a glob
  read beneath its start, a forged row escaped, `a_rule_holds_in_any_letter_case_only_where_git_says_so`), after an independent review of the first draft.
- `executor::session::sim_run::tools::search` (`sim_search_a_grep_a_window_and_an_edit_land_in_one_session`).
