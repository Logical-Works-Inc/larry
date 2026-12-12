//! The walk under a session's `grep` and `glob` (larry#948, ADR 0267): every file
//! beneath a start directory of the session tree, repo-relative and sorted.
//!
//! Every directory is opened through the held descriptor of its parent
//! (`fs::capability::Dir`, `openat` with `O_NOFOLLOW`), so a symlink is counted and
//! never followed (CWE-59), and a directory swapped for a link mid-walk is refused
//! by the kernel rather than entered. `.git` is never entered, in any case. Every
//! `.gitignore` from the root down to each directory is honoured, last rule winning,
//! as git reads them. The walk is bounded in entries listed and in depth; a bound
//! that stops it is named in what it returns, never silent (CWE-770). It reads no
//! clock and no random source: one tree, one walk.

use std::io;
use std::path::Path;
use std::rc::Rc;

use lgwks_std::fs::capability::{Dir, FileKind, ListLimits, OpenFlags};
use lgwks_std::glob::GlobPattern;

use super::author::is_writable_path;
use crate::governance::read::read_open;

/// Most directory entries one walk lists, across every directory.
pub(crate) const MAX_ENTRIES: usize = 50_000;

/// Deepest directory a walk enters, counted from the root.
pub(crate) const MAX_DEPTH: usize = 64;

/// Most bytes of names one directory listing keeps.
const LIST_NAME_BYTES: usize = 16 << 20;

/// Longest `.gitignore` the walk reads; a longer one is read no further.
const MAX_IGNORE_BYTES: u64 = 65_536;

/// Most ignore rules one walk holds, so matching stays linear in the tree.
const MAX_RULES: usize = 1024;

/// What stopped a walk before it saw the whole tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bound {
    /// The walk listed [`MAX_ENTRIES`] entries.
    Entries,
    /// A directory sat deeper than [`MAX_DEPTH`]; it was not entered.
    Depth,
}

/// Why a walk could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unwalkable {
    /// The start is not a repo-relative path beneath the tree, or passes a symlink
    /// or a `.git`.
    Outside(String),
    /// The start names nothing.
    Missing(String),
    /// The start is neither a directory nor a regular file.
    NotSearchable(String),
}

/// Every file a walk found, and what it passed over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Walked {
    /// Each regular file, repo-relative with `/` separators, sorted bytewise.
    pub(crate) files: Vec<String>,
    /// Symlinks met and not followed.
    pub(crate) links: usize,
    /// Entries whose names are not UTF-8, or that vanished between the listing and
    /// the look at them.
    pub(crate) unaddressable: usize,
    /// What stopped the walk early, if anything did.
    pub(crate) stopped: Option<Bound>,
}

/// One rule of a `.gitignore`.
#[derive(Debug)]
struct Rule {
    /// The directory holding the `.gitignore`, repo-relative, empty at the root.
    base: String,
    /// The pattern, without its `!`, leading `/` or trailing `/`.
    glob: GlobPattern,
    /// A `!` rule: it re-includes what an earlier rule ignored.
    negated: bool,
    /// A trailing `/`: the rule matches directories only.
    directory: bool,
    /// The pattern holds a `/`: it matches the path beneath its base, not a name at
    /// any depth.
    anchored: bool,
}

/// The ignore rules in force, in the order git reads them: shallower files first.
#[derive(Debug, Default)]
pub(crate) struct Rules(Vec<Rule>);

impl Rules {
    /// Adds the rules of the `.gitignore` text of the directory `base`. A line the
    /// strict glob dialect cannot compile is passed over, as git passes over a
    /// pattern it cannot use.
    pub(crate) fn add(&mut self, base: &str, text: &str) {
        for line in text.lines() {
            if self.0.len() >= MAX_RULES {
                return;
            }
            let Some((pattern, negated, directory, anchored)) = rule_of(line) else {
                continue;
            };
            if let Ok(glob) = GlobPattern::compile(pattern) {
                self.0.push(Rule {
                    base: base.to_owned(),
                    glob,
                    negated,
                    directory,
                    anchored,
                });
            }
        }
    }

    /// Whether the repo-relative `path`, a directory when `directory`, is ignored:
    /// the last rule that matches it decides.
    pub(crate) fn ignored(&self, path: &str, directory: bool) -> bool {
        let mut verdict = false;
        for rule in &self.0 {
            if rule.directory && !directory {
                continue;
            }
            let beneath = if rule.base.is_empty() {
                Some(path)
            } else {
                path.strip_prefix(rule.base.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
            };
            let Some(beneath) = beneath else {
                continue;
            };
            let target = if rule.anchored {
                beneath
            } else {
                beneath.rsplit('/').next().unwrap_or(beneath)
            };
            if rule.glob.is_match(target) {
                verdict = !rule.negated;
            }
        }
        verdict
    }
}

/// One `.gitignore` line as a pattern and its flags: negated, directory only and
/// anchored. `None` for a blank line or a comment.
fn rule_of(line: &str) -> Option<(&str, bool, bool, bool)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (negated, rest) = match line.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let rest = rest
        .strip_prefix('\\')
        .unwrap_or(rest)
        .trim_end_matches(' ');
    let (directory, rest) = match rest.strip_suffix('/') {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    let anchored = rest.contains('/');
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    (!rest.is_empty()).then_some((rest, negated, directory, anchored))
}

/// The `.gitignore` text of `directory`, or nothing when it has none it can read.
fn ignore_text(directory: &Dir) -> Option<String> {
    if !matches!(directory.kind(".gitignore"), Ok(FileKind::File)) {
        return None;
    }
    let file = directory.open_entry(".gitignore", OpenFlags::read()).ok()?;
    let bytes = match read_open(&file, MAX_IGNORE_BYTES, || Ok(())) {
        Ok(bytes) => bytes,
        Err(_) => return None,
    };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `parent` joined to `name` with a `/`, or `name` at the root.
fn joined(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

/// Whether `start` names the root of the tree: empty or `.`.
fn is_root(start: &str) -> bool {
    matches!(start.trim_end_matches('/'), "" | ".")
}

/// The directory `start` names beneath `root`, opened component by component
/// through held descriptors, with the rules of every `.gitignore` above it; or
/// the file it names, as the one file of the walk.
fn opened(root: &Path, start: &str, rules: &mut Rules) -> Result<Opened, Unwalkable> {
    let outside = || Unwalkable::Outside(start.to_owned());
    let mut directory =
        Dir::open(root).map_err(|_unopened| Unwalkable::Missing(String::from(".")))?;
    if is_root(start) {
        return Ok(Opened::Directory(directory, String::new()));
    }
    let start = start.trim_end_matches('/');
    if !is_writable_path(start) {
        return Err(outside());
    }
    let mut relative = String::new();
    let parts: Vec<&str> = start.split('/').collect();
    let last = parts.len().saturating_sub(1);
    for (at, name) in parts.iter().copied().enumerate() {
        if let Some(text) = ignore_text(&directory) {
            rules.add(&relative, &text);
        }
        relative = joined(&relative, name);
        match directory.kind(name) {
            Ok(FileKind::Directory) => {
                directory = directory.open_subdir(name).map_err(|_swapped| outside())?;
            }
            Ok(FileKind::File) if at == last => return Ok(Opened::File(relative)),
            Ok(FileKind::Symlink) => return Err(outside()),
            Ok(_) => return Err(Unwalkable::NotSearchable(start.to_owned())),
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => {
                return Err(Unwalkable::Missing(start.to_owned()));
            }
            Err(_) => return Err(outside()),
        }
    }
    Ok(Opened::Directory(directory, relative))
}

/// What a start opened to.
enum Opened {
    /// A directory, held, with its repo-relative path.
    Directory(Dir, String),
    /// A regular file, by its repo-relative path.
    File(String),
}

/// Every file beneath `start` in the tree `root`, as [`Walked`] describes. A start
/// that names a regular file walks to that one file, ignored or not: it was named.
pub(crate) fn walk(root: &Path, start: &str) -> Result<Walked, Unwalkable> {
    let mut rules = Rules::default();
    let (top, relative) = match opened(root, start, &mut rules)? {
        Opened::File(path) => {
            return Ok(Walked {
                files: vec![path],
                ..Walked::default()
            });
        }
        Opened::Directory(directory, relative) => (directory, relative),
    };
    let mut walked = Walked::default();
    let mut listed: usize = 0;
    walk_from(top, relative, &mut rules, &mut walked, &mut listed);
    walked.files.sort();
    Ok(walked)
}

/// A directory waiting to be walked: the held parent it is opened through (`None`
/// for the start, which is already open), its name there, its repo-relative path
/// and its depth.
type Pending = (Rc<Dir>, Option<String>, String, usize);

/// Walks every directory beneath `top` depth first into `walked`. A child is opened
/// only when it is walked, through its held parent, so the descriptors open at once
/// are the directories on the current path, never a whole level.
fn walk_from(
    top: Dir,
    relative: String,
    rules: &mut Rules,
    walked: &mut Walked,
    listed: &mut usize,
) {
    let mut pending: Vec<Pending> = vec![(Rc::new(top), None, relative, 0)];
    while let Some((parent, name, relative, depth)) = pending.pop() {
        let directory = match name {
            None => parent,
            Some(ref name) => match parent.open_subdir(name) {
                Ok(child) => Rc::new(child),
                Err(_) => {
                    walked.unaddressable = walked.unaddressable.saturating_add(1);
                    continue;
                }
            },
        };
        if let Some(text) = ignore_text(&directory) {
            rules.add(&relative, &text);
        }
        let room = MAX_ENTRIES.saturating_sub(*listed);
        if room == 0 {
            walked.stopped = Some(Bound::Entries);
            return;
        }
        let Ok(listing) = directory.entry_names(ListLimits::new(room, LIST_NAME_BYTES)) else {
            walked.unaddressable = walked.unaddressable.saturating_add(1);
            continue;
        };
        *listed = listed.saturating_add(listing.names().len());
        walked.unaddressable = walked.unaddressable.saturating_add(listing.unaddressable());
        let mut children = Vec::new();
        for name in listing.names() {
            if name.eq_ignore_ascii_case(".git") {
                continue;
            }
            let path = joined(&relative, name);
            match directory.kind(name) {
                Ok(FileKind::Directory) if !rules.ignored(&path, true) => {
                    if depth.saturating_add(1) > MAX_DEPTH {
                        walked.stopped.get_or_insert(Bound::Depth);
                    } else {
                        children.push((name.clone(), path));
                    }
                }
                Ok(FileKind::File) if !rules.ignored(&path, false) => walked.files.push(path),
                Ok(FileKind::Symlink) if !rules.ignored(&path, false) => {
                    walked.links = walked.links.saturating_add(1);
                }
                Ok(_) => {}
                Err(_) => walked.unaddressable = walked.unaddressable.saturating_add(1),
            }
        }
        if listing.is_truncated() {
            walked.stopped = Some(Bound::Entries);
            return;
        }
        // Pushed in reverse, so the first name is walked first.
        for (name, path) in children.into_iter().rev() {
            let child = (
                Rc::clone(&directory),
                Some(name),
                path,
                depth.saturating_add(1),
            );
            pending.push(child);
        }
    }
}
