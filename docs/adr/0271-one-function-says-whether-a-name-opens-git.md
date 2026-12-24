---
type: ADR
title: "ADR 0271: one function says whether a name opens .git"
description: Why every guard of .git asks one function built from git's own rules, on every platform, and why a copy and a search leave such a name out and say so.
resource: /docs/adr/0271-one-function-says-whether-a-name-opens-git.md
tags: [larry, adr, executor, security, workspace, search, windows, macos]
generated: {by: claude-code, at: 2026-12-24}
verified: {by: claude-code, method: "executor::dotgit::sim, red then green, against git fsck on Linux; nothing ran on macOS or Windows, 2026-12-24"}
status: proposed
stale_after: 2027-06-24
sources: [larry#1071, larry#1068, larry#335, ADR 0046, ADR 0133, ADR 0267, "https://github.com/git/git/blob/master/path.c", "https://github.com/git/git/blob/master/utf8.c", "https://github.com/git/git/blob/master/read-cache.c", CVE-2014-9390, CVE-2019-1352, CVE-2019-1353, CWE-22, CWE-178]
---

# 0271: one function says whether a name opens `.git`

Status: proposed, 2026-12-24 (larry#1071). Amends ADR 0046, ADR 0133 and ADR 0267, whose guards
compared a name with `.git`, letter case aside.

## Context

A file system can open one folder by several names. HFS+ passes over some code points, so
`.g<U+200C>it` opens `.git`. Windows opens it as `git~1`, as `.git ` or `.git.`, and as
`.git::$INDEX_ALLOCATION`, and reads `a\.git` as two names. A write through any of them reaches
`.git/hooks`, which git then runs. Git refuses these names itself, since CVE-2014-9390.

## Decision

- `executor::dotgit::reaches_git` answers for one component of a path. It follows `is_ntfs_dotgit`
  and `is_hfs_dotgit`, with a backslash ending a component as in `verify_path`. It allocates nothing.
- It is stricter than git in two ways. Both rules hold on every platform, since a volume of either
  kind can be mounted on any; git turns the HFS+ rule on for macOS alone. And the HFS+ rule is asked
  after a backslash too, where git asks the NTFS one.
- A write is refused: a brief, a read, an edit, a patch, a proof's outcomes file, a finish's
  artifact and the start of a search (all `is_writable_path`), and `/export`.
- A copy of a folder and a search leave such an entry out, folder or file, and say so. The copy
  tells the host one `withheld` event, which the terminal shows as a warning; a search counts it in
  its `skipped:` line. `.git` itself is passed over in silence by a walk, as before.
- `git apply` and the listing in the person's folder run with `core.protectHFS` and
  `core.protectNTFS` on, whatever the folder's own config says: a command in the copy can make a file
  no guard saw, and its diff is refused whole.

## Consequences

- A project that holds a file named `git~1` still opens. It did not before: the copy's `git add`
  refused the name and with it the folder. The model does not see that file and cannot change it.
- `.gitignore`, `.gitmodules`, `.github`, `git~10` and `x.git` are ordinary names, as they are to git.
- When a command in the copy makes such a name that git's own default refuses, such as `git~1`, the
  diff fails as it did before, so that session's change cannot be offered.
- Not covered, as in git: a `.git` whose short name is not `git~1`, which needs another entry of the
  folder to have taken that name first.
- `larry exec` clones with git's own defaults. A commit that carries an HFS+ spelling is checked out
  on Linux as an ordinary file, in a clone whose git folder lies outside the tree.

## Rejected

- Refusing to open a folder that holds such a name: on Linux it is an ordinary file, and the folder
  would stay shut until the person renamed it.
- Leaving it out in silence: a person could not tell why the model does not see the file.
- Each rule on its own platform, or a probe of the volume: a network share or a USB disk
  breaks the first, and a probe writes to the person's folder.
- Calling `git check-ref-format` or `git fsck` per name: a process per path. `git fsck` is the tests'
  oracle instead.

## Falsifiers

- A name on which `reaches_git` and `git fsck` differ with no backslash in it.
- A guard that compares a name with `.git` by itself.
