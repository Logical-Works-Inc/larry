//! The walk under a session's `grep` and `glob` (larry#948, ADR 0267): every file
//! beneath a start directory of the session tree, repo-relative and sorted.
//!
//! Every directory is opened through the held descriptor of its parent
//! (`fs::capability::Dir`, `openat` with `O_NOFOLLOW`), so a symlink is counted and
//! never followed (CWE-59), and a directory swapped for a link mid-walk is refused
//! by the kernel rather than entered. `.git` is never entered, in any case, nor is another
//! name that can open it, which is counted (larry#1071). The
//! root's `.git/info/exclude` and every `.gitignore` from the root down to each
//! directory are honoured, last rule winning, as git reads them: escapes, character
//! classes with their POSIX names, `**` and `X/**`. A rule only holds beneath its
//! own directory, so a sibling's rules never count against another's. Rules are
//! bounded in length and in number and bytes in force, so matching stays linear;
//! a rule passed over is counted, never silent. The walk is bounded in entries
//! listed and in depth, and it stops when the person cancels; a bound that stops it
//! is named in what it returns (CWE-770). It reads no clock and no random source:
//! one tree, one walk.

use std::borrow::Cow;
use std::cell::Cell;
use std::io::{self, Read};
use std::path::Path;
use std::rc::Rc;

use lgwks_std::fs::capability::{Dir, FileKind, ListLimits, OpenFlags};
use lgwks_std::glob::GlobPattern;

use super::author::is_writable_path;
use super::dotgit::reaches_git;

/// Most directory entries one walk lists, across every directory.
pub(crate) const MAX_ENTRIES: usize = 50_000;

/// Deepest directory a walk enters, counted from the root.
pub(crate) const MAX_DEPTH: usize = 64;

/// Most bytes of names one directory listing keeps.
const LIST_NAME_BYTES: usize = 16_777_216;

/// Most bytes of one ignore file the walk reads; the rest is passed over and counted.
const MAX_IGNORE_BYTES: usize = 65_536;

/// Whether git reads ignore rules without letter case, as it sets `core.ignorecase` in a new
/// repository on the file systems Windows and macOS come with.
const FOLDS_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// Longest ignore rule the walk compiles, in bytes; a longer one is passed over.
pub(crate) const MAX_RULE_BYTES: usize = 256;

/// Most ignore rules in force at one directory: its own and its ancestors'.
pub(crate) const MAX_RULES: usize = 512;

/// Most bytes of ignore rules in force at one directory, so one path is matched
/// against a bounded pattern length (the matcher is linear in pattern times path).
pub(crate) const MAX_RULES_BYTES: usize = 16_384;

/// Most matching work one walk spends on its ignore rules, counted as each full match
/// costs: pattern bytes times path bytes (about a second on this matcher). Past it the
/// walk stops and says so, so a repository's own rules cannot stall a session.
pub(crate) const MAX_MATCH_WORK: u64 = 2_147_483_648;

/// What stopped a walk before it saw the whole tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bound {
    /// The walk listed [`MAX_ENTRIES`] entries.
    Entries,
    /// A directory sat deeper than [`MAX_DEPTH`]; it was not entered.
    Depth,
    /// The person cancelled the session.
    Cancelled,
    /// The ignore rules cost [`MAX_MATCH_WORK`] to match.
    Work,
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
    /// A directory on the way to the start would not open, and the kind of error.
    Unopened(String, io::ErrorKind),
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
    /// Entries passed over because their names can open `.git` on some file system, though they
    /// are not spelled `.git` (larry#1071).
    pub(crate) disguised: usize,
    /// Ignore rules not honoured: malformed, too long, past a bound in force, or in
    /// the part of an ignore file past [`MAX_IGNORE_BYTES`] (one for each such file).
    pub(crate) unheeded: usize,
    /// What stopped the walk early, if anything did.
    pub(crate) stopped: Option<Bound>,
}

/// One rule of an ignore file.
#[derive(Debug)]
struct Rule {
    /// The directory holding the ignore file, repo-relative, empty at the root, in lower case when
    /// the rules hold in any case.
    base: String,
    /// The pattern, without its `!`, leading `/` or trailing `/`, in the walk's dialect.
    glob: GlobPattern,
    /// Its length in bytes, counted against [`MAX_RULES_BYTES`].
    bytes: usize,
    /// The literal text every match starts with, so most paths are judged without
    /// a full match.
    prefix: String,
    /// The literal text every match ends with.
    suffix: String,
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
pub(crate) struct Rules {
    /// The rules, each beneath the directory of the file that holds it.
    held: Vec<Rule>,
    /// Bytes of the rules held.
    bytes: usize,
    /// Rules passed over, as [`Walked::unheeded`] counts them.
    unheeded: usize,
    /// Matching work spent so far, as [`MAX_MATCH_WORK`] counts it.
    work: Cell<u64>,
    /// The rules hold for a name in any ASCII letter case, as under git's `core.ignorecase`.
    any_case: bool,
}

impl Rules {
    /// No rules yet; those added hold in any letter case with `any_case`.
    pub(crate) fn new(any_case: bool) -> Self {
        Self {
            any_case,
            ..Self::default()
        }
    }

    /// `text` in the case the rules are held in: git folds ASCII letters and no others.
    fn cased<'text>(&self, text: &'text str) -> Cow<'text, str> {
        if self.any_case {
            Cow::Owned(text.to_ascii_lowercase())
        } else {
            Cow::Borrowed(text)
        }
    }

    /// Adds the rules of the ignore text of the directory `base`. A line git would
    /// read but this walk cannot honour (malformed, longer than [`MAX_RULE_BYTES`] or
    /// past a bound in force) is passed over and counted.
    pub(crate) fn add(&mut self, base: &str, text: &str) {
        for line in text.lines() {
            let Some(Parsed {
                pattern,
                negated,
                directory,
                anchored,
            }) = rule_of(line)
            else {
                continue;
            };
            let room = self.held.len() < MAX_RULES
                && self.bytes.saturating_add(pattern.len()) <= MAX_RULES_BYTES;
            let compiled = (room && pattern.len() <= MAX_RULE_BYTES)
                .then(|| git_glob(pattern, self.any_case))
                .flatten()
                .map(|translated| {
                    GlobPattern::compile(&translated).map(|glob| (glob, literal_ends(&translated)))
                });
            let Some(Ok((glob, (prefix, suffix)))) = compiled else {
                self.unheeded = self.unheeded.saturating_add(1);
                continue;
            };
            self.bytes = self.bytes.saturating_add(pattern.len());
            self.held.push(Rule {
                base: self.cased(base).into_owned(),
                glob,
                bytes: pattern.len(),
                prefix,
                suffix,
                negated,
                directory,
                anchored,
            });
        }
    }

    /// Drops every rule past the first `kept`: the walk left the directories that
    /// held them.
    fn truncate(&mut self, kept: usize) {
        let dropped = self.held.split_off(kept.min(self.held.len()));
        let freed = dropped
            .iter()
            .fold(0_usize, |sum, rule| sum.saturating_add(rule.bytes));
        self.bytes = self.bytes.saturating_sub(freed);
    }

    /// Whether the repo-relative `path`, a directory when `directory`, is ignored:
    /// the last rule that matches it decides.
    pub(crate) fn ignored(&self, path: &str, directory: bool) -> bool {
        let path = &*self.cased(path);
        let mut verdict = false;
        for rule in &self.held {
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
            let target = match beneath.rsplit_once('/') {
                Some((_, name)) if !rule.anchored => name,
                Some(_) | None => beneath,
            };
            // The suffix is looked for past the prefix, so the two never overlap.
            let admitted = target
                .strip_prefix(rule.prefix.as_str())
                .is_some_and(|rest| rest.ends_with(rule.suffix.as_str()));
            if !admitted {
                continue;
            }
            let spent = match u64::try_from(rule.bytes.saturating_mul(target.len().max(1))) {
                Ok(cost) => self.work.get().saturating_add(cost),
                Err(_wider_than_u64) => u64::MAX,
            };
            self.work.set(spent);
            if rule.glob.is_match(target) {
                verdict = !rule.negated;
            }
        }
        verdict
    }
}

/// The literal text before the first and after the last wildcard or class of the
/// translated pattern `glob`: every path it matches starts and ends with them.
fn literal_ends(glob: &str) -> (String, String) {
    let wild = |scalar: char| matches!(scalar, '*' | '?' | '[' | ']');
    let (Some(head), Some(last)) = (glob.find(wild), glob.rfind(wild)) else {
        return (glob.to_owned(), String::new());
    };
    // The wildcards are ASCII, so both cuts fall on character boundaries.
    let prefix = glob.split_at(head).0;
    let suffix = glob.split_at(last.saturating_add(1)).1;
    // A `/` beside a `**` belongs to it and may match nothing (`**/c.log` matches `c.log`),
    // so it is no literal end.
    (
        less_trailing(prefix, '/').to_owned(),
        less_leading(suffix, '/').to_owned(),
    )
}

/// `text` less one leading `mark`, when it starts with one.
fn less_leading(text: &str, mark: char) -> &str {
    let cut = if text.starts_with(mark) {
        mark.len_utf8()
    } else {
        0
    };
    text.split_at(cut).1
}

/// `text` less one trailing `mark`, when it ends with one.
fn less_trailing(text: &str, mark: char) -> &str {
    let kept = if text.ends_with(mark) {
        text.len().saturating_sub(mark.len_utf8())
    } else {
        text.len()
    };
    text.split_at(kept).0
}

/// One ignore line as git reads it, before its pattern is translated.
struct Parsed<'line> {
    /// The pattern, without its `!`, leading `/` or trailing `/`.
    pattern: &'line str,
    /// A leading `!`.
    negated: bool,
    /// A trailing `/`.
    directory: bool,
    /// A `/` anywhere but at the end.
    anchored: bool,
}

/// One ignore line as a pattern and its flags. `None` for a blank line or a
/// comment. Trailing spaces go unless escaped; every other escape is left for
/// [`git_glob`].
fn rule_of(line: &str) -> Option<Parsed<'_>> {
    let line = less_trailing(line, '\r');
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (negated, mut rest) = match line.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    while let Some(trimmed) = rest.strip_suffix(' ') {
        if trimmed.ends_with('\\') {
            break;
        }
        rest = trimmed;
    }
    let (directory, rest) = match rest.strip_suffix('/') {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    let anchored = rest.contains('/');
    let rest = less_leading(rest, '/');
    (!rest.is_empty()).then_some(Parsed {
        pattern: rest,
        negated,
        directory,
        anchored,
    })
}

/// Each POSIX class name git reads in a bracket expression, and its ranges.
const POSIX_CLASSES: [(&str, &str); 9] = [
    ("digit", "0-9"),
    ("alpha", "a-zA-Z"),
    ("alnum", "a-zA-Z0-9"),
    ("upper", "A-Z"),
    ("lower", "a-z"),
    ("xdigit", "0-9a-fA-F"),
    ("space", " \t\n\r\x0b\x0c"),
    ("blank", " \t"),
    ("punct", ":-@!-/[-`{-~"),
];

/// The ranges a POSIX class name stands for inside a bracket expression.
fn posix_class(name: &str) -> Option<&'static str> {
    POSIX_CLASSES
        .iter()
        .find(|&&(class, _)| class == name)
        .map(|&(_, ranges)| ranges)
}

/// A gitignore pattern in the walk's glob dialect, or `None` when git's reading of
/// it cannot be kept: an escape makes its character literal (`[*]` for a wildcard),
/// a POSIX class becomes its ranges, a `**` inside a component is a `*`, as git
/// reads it, and a trailing `/**` matches only what is beneath, never the directory
/// itself. With `any_case` it is to be matched against a path in lower case.
fn git_glob(pattern: &str, any_case: bool) -> Option<String> {
    let cased = |scalar: char| {
        if any_case {
            scalar.to_ascii_lowercase()
        } else {
            scalar
        }
    };
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len().saturating_add(4));
    let mut at = 0;
    while let Some(&current) = chars.get(at) {
        match current {
            '\\' => {
                let escaped = *chars.get(at.saturating_add(1))?;
                if matches!(escaped, '*' | '?' | '[') {
                    out.push('[');
                    out.push(escaped);
                    out.push(']');
                } else {
                    // Git makes the name small but not this letter, so a capital matches nothing.
                    out.push(escaped);
                }
                at = at.saturating_add(2);
            }
            '[' => at = bracket(&chars, at, any_case, &mut out)?,
            '*' => {
                let run = chars
                    .get(at..)?
                    .iter()
                    .take_while(|&&star| star == '*')
                    .count()
                    .max(1);
                let after = at.saturating_add(run);
                // A run opens at the start or after a `/`, and shuts at the end or before one.
                let before = at.checked_sub(1).and_then(|back| chars.get(back));
                let open = matches!(before, None | Some(&'/'));
                let shut = matches!(chars.get(after), None | Some(&'/'));
                out.push_str(if run >= 2 && open && shut { "**" } else { "*" });
                at = after;
            }
            other => {
                out.push(cased(other));
                at = at.saturating_add(1);
            }
        }
    }
    if out.ends_with("/**") {
        out.push_str("/*");
    }
    Some(out)
}

/// The small letters, as a range, of the capitals in the range from `low` over the `-` at `dash`.
fn small_letters(low: char, chars: &[char], dash: usize) -> Option<String> {
    let high = match *chars.get(dash.saturating_add(1))? {
        ']' => return None,
        '\\' => *chars.get(dash.saturating_add(2))?,
        high => high,
    };
    let (low, high) = (low.max('A'), high.min('Z'));
    (low <= high).then(|| format!("{}-{}", low.to_ascii_lowercase(), high.to_ascii_lowercase()))
}

/// Copies the bracket expression opening at `open` into `out`, its POSIX classes as
/// ranges and its escapes as their characters; the index past it, or `None` when it
/// is not closed.
///
/// With `any_case` a range of capitals also takes its small letters, and a capital alone matches
/// nothing: git's `wildmatch.c` compares it with the letter already made small.
fn bracket(chars: &[char], open: usize, any_case: bool, out: &mut String) -> Option<usize> {
    out.push('[');
    let mut at = open.saturating_add(1);
    if let Some(&negation) = chars.get(at).filter(|&&first| matches!(first, '!' | '^')) {
        out.push(negation);
        at = at.saturating_add(1);
    }
    let first = at;
    // An escaped `-` is a member, never a range: it goes last, where it is literal.
    let mut dash = false;
    // The small letters of the ranges, and the member a `-` would range from.
    let mut small = String::new();
    let mut from = None;
    // Whether the next member ends a range: no `-` ranges from it.
    let mut over = false;
    loop {
        let current = *chars.get(at)?;
        if current == ']' && at != first {
            // A last `-` is a member too, and what follows it would make it a range.
            if !small.is_empty() && out.ends_with('-') {
                out.pop();
                dash = true;
            }
            out.push_str(&small);
            if dash {
                out.push('-');
            }
            out.push(']');
            return Some(at.saturating_add(1));
        }
        if current == '[' && chars.get(at.saturating_add(1)) == Some(&':') {
            let rest: String = chars.get(at.saturating_add(2)..)?.iter().collect();
            let name = rest.split(":]").next().filter(|_| rest.contains(":]"))?;
            out.push_str(posix_class(name)?);
            if any_case && name == "upper" {
                small.push_str("a-z");
            }
            (from, over) = (None, false);
            at = at.saturating_add(name.chars().count()).saturating_add(4);
        } else if current == '\\' {
            let escaped = *chars.get(at.saturating_add(1))?;
            if escaped == '-' {
                dash = true;
            } else {
                out.push(escaped);
                from = (!over).then_some(escaped);
            }
            over = false;
            at = at.saturating_add(2);
        } else {
            let low = from.take().filter(|_| current == '-');
            if low.is_none() && !over {
                from = Some(current);
            }
            over = low.is_some();
            if any_case {
                small.extend(low.and_then(|low| small_letters(low, chars, at)));
            }
            out.push(current);
            at = at.saturating_add(1);
        }
    }
}

/// An ignore file's text, as [`ignore_text`] reads it.
struct IgnoreText {
    /// Its first [`MAX_IGNORE_BYTES`], cut at the last line end when it is longer.
    text: String,
    /// Whether it was longer.
    cut: bool,
}

/// The text of the ignore file `name` in `directory`: its first
/// [`MAX_IGNORE_BYTES`], cut at the last line end when it is longer, and whether it
/// was cut. `None` when it has none; an error when it has one it cannot read.
fn ignore_text(directory: &Dir, name: &str) -> io::Result<Option<IgnoreText>> {
    if !matches!(directory.kind(name), Ok(FileKind::File)) {
        return Ok(None);
    }
    let file = directory.open_entry(name, OpenFlags::read())?;
    let mut bytes = Vec::new();
    let limit = u64::try_from(MAX_IGNORE_BYTES)
        .map_err(io::Error::other)?
        .saturating_add(1);
    file.take(limit).read_to_end(&mut bytes)?;
    // A byte past the bound means the file is longer.
    let cut = bytes.get(MAX_IGNORE_BYTES).is_some();
    if cut {
        let end = bytes
            .split_at(MAX_IGNORE_BYTES)
            .0
            .iter()
            .rposition(|&byte| byte == b'\n');
        match end {
            Some(end) => bytes.truncate(end),
            None => bytes.clear(),
        }
    }
    Ok(Some(IgnoreText {
        text: String::from_utf8_lossy(&bytes).into_owned(),
        cut,
    }))
}

/// Adds the rules of `directory`'s ignore file `name`, held beneath `base`; one it
/// cannot read counts as unheeded, as git would skip it too.
fn heed(directory: &Dir, name: &str, base: &str, rules: &mut Rules) {
    match ignore_text(directory, name) {
        Ok(Some(IgnoreText { text, cut })) => {
            rules.add(base, &text);
            if cut {
                rules.unheeded = rules.unheeded.saturating_add(1);
            }
        }
        Ok(None) => {}
        Err(_unread) => rules.unheeded = rules.unheeded.saturating_add(1),
    }
}

/// The root's `.git/info/exclude`, which git reads before every `.gitignore`.
fn heed_exclude(root: &Dir, rules: &mut Rules) {
    if !matches!(root.kind(".git"), Ok(FileKind::Directory)) {
        return;
    }
    let Ok(git) = root.open_subdir(".git") else {
        return;
    };
    if let Ok(info) = git.open_subdir("info") {
        heed(&info, "exclude", "", rules);
    }
}

/// `parent` joined to `name` with a `/`, or `name` at the root.
fn joined(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

/// `start` without a leading `./` or trailing `/`: the repo-relative path it names,
/// empty for the root.
pub(crate) fn normalized(start: &str) -> &str {
    let mut start = start;
    while let Some(rest) = start.strip_prefix("./") {
        start = rest;
    }
    match start.trim_end_matches('/') {
        "." => "",
        trimmed => trimmed,
    }
}

/// The directory `start` names beneath `root`, opened component by component
/// through held descriptors, with the root's exclude file and the rules of every
/// `.gitignore` above it; or the file it names, as the one file of the walk.
fn opened(root: &Path, start: &str, rules: &mut Rules) -> Result<Opened, Unwalkable> {
    let outside = || Unwalkable::Outside(start.to_owned());
    let mut directory =
        Dir::open(root).map_err(|why| Unwalkable::Unopened(String::from("."), why.kind()))?;
    heed_exclude(&directory, rules);
    let named = normalized(start);
    if named.is_empty() {
        return Ok(Opened::Directory(directory, String::new()));
    }
    if !is_writable_path(named) {
        return Err(outside());
    }
    let mut relative = String::new();
    let parts: Vec<&str> = named.split('/').collect();
    let last = parts.len().saturating_sub(1);
    for (at, name) in parts.iter().copied().enumerate() {
        heed(&directory, ".gitignore", &relative, rules);
        relative = joined(&relative, name);
        match directory.kind(name) {
            Ok(FileKind::Directory) => {
                directory = directory
                    .open_subdir(name)
                    .map_err(|why| Unwalkable::Unopened(start.to_owned(), why.kind()))?;
            }
            Ok(FileKind::File) if at == last => return Ok(Opened::File(relative)),
            Ok(FileKind::Symlink) => return Err(outside()),
            Ok(_) => return Err(Unwalkable::NotSearchable(start.to_owned())),
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => {
                return Err(Unwalkable::Missing(start.to_owned()));
            }
            Err(why) => return Err(Unwalkable::Unopened(start.to_owned(), why.kind())),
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

/// Every file beneath `start` in the tree `root`, as [`Walked`] describes; it stops
/// once `cancelled` says so, polled once a directory. A start that names a regular
/// file walks to that one file, ignored or not: it was named.
pub(crate) fn walk(
    root: &Path,
    start: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Walked, Unwalkable> {
    walk_as(root, start, FOLDS_CASE, cancelled)
}

/// [`walk`], its ignore rules held in any letter case with `any_case`.
pub(crate) fn walk_as(
    root: &Path,
    start: &str,
    any_case: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Walked, Unwalkable> {
    let mut rules = Rules::new(any_case);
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
    walk_from(top, relative, &mut rules, &mut walked, cancelled);
    walked.unheeded = rules.unheeded;
    walked.files.sort();
    Ok(walked)
}

/// A directory waiting to be walked.
struct Pending {
    /// The held parent it is opened through.
    parent: Rc<Dir>,
    /// Its name there; `None` for the start, which is the parent itself.
    name: Option<String>,
    /// Its repo-relative path.
    relative: String,
    /// Its depth beneath the start.
    depth: usize,
    /// The rules in force at its parent: those of its ancestors' ignore files.
    inherited: usize,
}

/// Walks every directory beneath `top` depth first into `walked`. A child is opened
/// only when it is walked, through its held parent, so the descriptors open at once
/// are the directories on the current path, never a whole level; and the rules in
/// force are only those of the directories on that path.
fn walk_from(
    top: Dir,
    relative: String,
    rules: &mut Rules,
    walked: &mut Walked,
    cancelled: &dyn Fn() -> bool,
) {
    let mut listed: usize = 0;
    let mut pending = vec![Pending {
        parent: Rc::new(top),
        name: None,
        relative,
        depth: 0,
        inherited: rules.held.len(),
    }];
    while let Some(next) = pending.pop() {
        if cancelled() {
            walked.stopped = Some(Bound::Cancelled);
            return;
        }
        let directory = match next.name {
            None => next.parent,
            Some(ref name) => match next.parent.open_subdir(name) {
                Ok(child) => Rc::new(child),
                Err(_) => {
                    walked.unaddressable = walked.unaddressable.saturating_add(1);
                    continue;
                }
            },
        };
        rules.truncate(next.inherited);
        heed(&directory, ".gitignore", &next.relative, rules);
        let room = MAX_ENTRIES.saturating_sub(listed);
        if room == 0 {
            walked.stopped = Some(Bound::Entries);
            return;
        }
        let Ok(listing) = directory.entry_names(ListLimits::new(room, LIST_NAME_BYTES)) else {
            walked.unaddressable = walked.unaddressable.saturating_add(1);
            continue;
        };
        listed = listed
            .saturating_add(listing.names().len())
            .saturating_add(listing.unaddressable());
        walked.unaddressable = walked.unaddressable.saturating_add(listing.unaddressable());
        let mut children = Vec::new();
        for name in listing.names() {
            if cancelled() {
                walked.stopped = Some(Bound::Cancelled);
                return;
            }
            if rules.work.get() > MAX_MATCH_WORK {
                walked.stopped = Some(Bound::Work);
                return;
            }
            if name.eq_ignore_ascii_case(".git") {
                continue;
            }
            if reaches_git(name) {
                walked.disguised = walked.disguised.saturating_add(1);
                continue;
            }
            let path = joined(&next.relative, name);
            let kind = directory.kind(name);
            // An ignored entry is passed over whatever it is, as git passes it over.
            if rules.ignored(&path, matches!(kind, Ok(FileKind::Directory))) {
                continue;
            }
            match kind {
                Ok(FileKind::Directory) => {
                    if next.depth.saturating_add(1) > MAX_DEPTH {
                        walked.stopped.get_or_insert(Bound::Depth);
                    } else {
                        children.push((name.clone(), path));
                    }
                }
                Ok(FileKind::File) => walked.files.push(path),
                Ok(FileKind::Symlink) => {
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
        let inherited = rules.held.len();
        // Pushed in reverse, so the first name is walked first.
        for (name, path) in children.into_iter().rev() {
            pending.push(Pending {
                parent: Rc::clone(&directory),
                name: Some(name),
                relative: path,
                depth: next.depth.saturating_add(1),
                inherited,
            });
        }
    }
}

/// The walk's rules at their bounds, cancellation and shown paths (larry#948).
#[cfg(test)]
#[path = "sim_search_rules.rs"]
mod sim;
