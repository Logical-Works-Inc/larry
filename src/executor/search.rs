//! A session's ranged read and its search (larry#948, ADR 0267).
//!
//! [`window`] shows a numbered window of a file's lines: up to [`READ_LINES`] lines
//! and [`READ_WINDOW_BYTES`], from a 1-based line or, negative, from the end; a
//! window that stops early names the next offset, and a line past [`LINE_BYTES`] is
//! cut at a character boundary and marked. The caller shows the digest of the whole
//! file above it, so an edit still names it.
//!
//! [`grep`] and [`glob`] search the session tree through `search_walk`: no symlink
//! is followed, `.git` is never entered and every `.gitignore` holds. A grep pattern
//! is a `lgwks_std::pattern` regex (linear time, its size and input bounded), so no
//! pattern can hang the session (CWE-1333). Each file is redacted before it is
//! matched, so what a search shows, and what a pattern can probe for, is what a
//! read would show (larry#589). Results are sorted by path then line and their
//! totals are exact; every bound that stops a search is named in the answer. One
//! tree, one answer: nothing here reads a clock or a random source.

use std::path::Path;

use lgwks_std::glob::GlobPattern;
use lgwks_std::json::{Value, json};
use lgwks_std::pattern::{BoundedRegex, PatternConfig, Regex};

use super::edit::MAX_FILE_BYTES;
use super::search_walk::{Bound, MAX_DEPTH, MAX_ENTRIES, Unwalkable, Walked, normalized, walk};
use crate::governance::read::{ReadFault, open_regular, read_open};

/// Most lines one read shows.
pub(crate) const READ_LINES: usize = 2000;
/// Most bytes of numbered lines one read shows.
pub(crate) const READ_WINDOW_BYTES: usize = 16_384;
/// Longest line a read shows whole, in bytes; a longer one is cut and marked.
pub(crate) const LINE_BYTES: usize = 2000;
/// Longest file a search reads; a longer one is passed over and counted. It is the
/// read's own bound, so every file a grep shows a line of can be read.
pub(crate) const SEARCH_FILE_BYTES: u64 = MAX_FILE_BYTES;
/// Most bytes one search reads across every file.
pub(crate) const SEARCH_BYTES: u64 = 67_108_864;
/// Most matching lines one grep shows.
pub(crate) const MAX_SHOWN_MATCHES: usize = 100;
/// Most paths one glob shows.
pub(crate) const MAX_SHOWN_PATHS: usize = 200;
/// Most bytes one search answer holds, past its summary.
pub(crate) const SEARCH_ANSWER_BYTES: usize = 16_384;
/// Longest matching line a grep shows whole; a longer one shows a cut around its
/// first match.
const MATCH_LINE_BYTES: usize = 300;
/// Bytes a cut matching line keeps ahead of its match.
const MATCH_LEAD_BYTES: usize = 80;
/// Most further files a grep names, with their counts, past its shown matches.
const MAX_MORE_FILES: usize = 50;
/// Most bytes of the further files a grep names.
const MORE_FILES_BYTES: usize = 4096;
/// Bytes at a file's start in which a NUL marks it binary.
const SNIFF_BYTES: usize = 8192;
/// Longest pattern a grep or glob takes, in bytes.
pub(crate) const MAX_PATTERN_BYTES: usize = 1024;
/// Largest compiled regex a grep builds, in bytes.
const COMPILED_BYTES: usize = 1_048_576;
/// Deepest nesting a grep pattern may hold.
const NESTING: u32 = 64;

/// Which lines a read shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    /// The first line, 1-based; a negative line counts from the end (`-1` is the
    /// last line) and `0` is the first.
    pub(crate) offset: i64,
    /// Most lines to show, at most [`READ_LINES`].
    pub(crate) limit: usize,
}

impl Span {
    /// The file from its first line, as much as one read shows.
    pub(crate) const WHOLE: Self = Self {
        offset: 1,
        limit: READ_LINES,
    };
}

/// A window of a file's lines, numbered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Window {
    /// The numbered lines, each `{number:>6}\t{line}` and a line end.
    pub(crate) text: String,
    /// The first line shown, 1-based; `0` for an empty file.
    pub(crate) first: usize,
    /// The last line shown, 1-based; `0` for an empty file.
    pub(crate) last: usize,
    /// Every line of the file.
    pub(crate) total: usize,
    /// Whether its lines end in CR LF, which the numbered lines do not show.
    pub(crate) crlf: bool,
}

impl Window {
    /// The line naming the window: which lines of how many, and where the next
    /// window starts when this one stopped early.
    pub(crate) fn heading(&self) -> String {
        if self.total == 0 {
            return String::from("the file is empty");
        }
        let mut shown = format!("lines {}-{} of {}", self.first, self.last, self.total);
        if self.crlf {
            shown.push_str("; CRLF line ends");
        }
        if self.last != self.total {
            let next = self.last.saturating_add(1);
            format!("{shown}; more: read with offset {next}")
        } else {
            shown
        }
    }
}

/// `line` cut to at most `bound` bytes at a character boundary.
fn cut_at(line: &str, bound: usize) -> &str {
    // `floor_char_boundary` returns a char boundary at most `line.len()`, as `split_at` needs.
    line.split_at(line.floor_char_boundary(bound)).0
}

/// The numbered window of `text` that `span` names, or the line count when the
/// offset is past the end.
pub(crate) fn window(text: &str, span: Span) -> Result<Window, usize> {
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let crlf = text.contains("\r\n");
    // A non-negative offset counts from line 1 (0 and 1 both name it); a negative
    // one counts back from the end.
    let start = match usize::try_from(span.offset) {
        Ok(line) => line.saturating_sub(1),
        Err(_negative) => match usize::try_from(span.offset.unsigned_abs()) {
            Ok(back) => total.saturating_sub(back),
            Err(_past_every_line) => 0,
        },
    };
    if total == 0 {
        return if start == 0 {
            Ok(Window {
                text: String::new(),
                first: 0,
                last: 0,
                total,
                crlf,
            })
        } else {
            Err(total)
        };
    }
    if start >= total {
        return Err(total);
    }
    let limit = span.limit.clamp(1, READ_LINES);
    let mut shown = String::new();
    let mut last = start;
    for (index, line) in lines.iter().enumerate().skip(start).take(limit) {
        let number = index.saturating_add(1);
        let kept = cut_at(line, LINE_BYTES);
        let mut row = format!("{number:>6}\t{kept}");
        if kept.len() != line.len() {
            let part = format!(" [line cut: {} bytes]", line.len());
            row.push_str(&part);
        }
        row.push('\n');
        if !shown.is_empty() && shown.len().saturating_add(row.len()) > READ_WINDOW_BYTES {
            break;
        }
        shown.push_str(&row);
        last = number;
    }
    Ok(Window {
        text: shown,
        first: start.saturating_add(1),
        last,
        total,
        crlf,
    })
}

/// A grep the model asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grep {
    /// The regex.
    pub(crate) pattern: String,
    /// The directory or file to search, repo-relative; empty or `.` is the root.
    pub(crate) path: String,
    /// A glob each searched path must match; one without `/` matches the name.
    pub(crate) include: Option<String>,
    /// Match without regard to case.
    pub(crate) ignore_case: bool,
}

/// A glob the model asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Glob {
    /// The glob; one without `/` matches a file's name at any depth.
    pub(crate) pattern: String,
    /// The directory to search, repo-relative; empty or `.` is the root.
    pub(crate) path: String,
}

/// Why a search ran nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unsearched {
    /// The regex does not compile under its bounds; the engine's reason.
    Regex(String),
    /// The glob is not of the strict dialect; the reason.
    Glob(String),
    /// The start path could not be walked.
    Start(Unwalkable),
}

impl std::fmt::Display for Unsearched {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Regex(ref why) => write!(out, "the pattern is not a usable regex: {why}"),
            Self::Glob(ref why) => write!(out, "the glob is not usable: {why}"),
            Self::Start(Unwalkable::Outside(ref path)) => write!(
                out,
                "path {path} is not a repo-relative path beneath the folder through no symlink or .git"
            ),
            Self::Start(Unwalkable::Missing(ref path)) => write!(out, "path {path} names nothing"),
            Self::Start(Unwalkable::NotSearchable(ref path)) => {
                write!(out, "path {path} is neither a directory nor a regular file")
            }
            Self::Start(Unwalkable::Unopened(ref path, kind)) => {
                write!(out, "path {path} could not be opened: {kind}")
            }
        }
    }
}

/// What one search found: the text the model is shown, and the record the sealed
/// report keeps, which holds counts and never a matched line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// The answer, summary first.
    pub(crate) text: String,
    /// The report's record of it.
    pub(crate) record: Value,
}

/// A glob compiled to match paths relative to the search's start: a pattern without
/// `/` matches a path's last component.
struct PathGlob {
    /// The compiled pattern.
    glob: GlobPattern,
    /// Whether it matches a name rather than the whole path.
    by_name: bool,
}

impl PathGlob {
    /// Compiles `pattern` under the strict dialect.
    fn new(pattern: &str) -> Result<Self, Unsearched> {
        if pattern.is_empty() || pattern.len() > MAX_PATTERN_BYTES {
            return Err(Unsearched::Glob(format!(
                "it must be 1 to {MAX_PATTERN_BYTES} bytes"
            )));
        }
        let pattern = pattern.trim_start_matches("./");
        let glob =
            GlobPattern::compile(pattern).map_err(|why| Unsearched::Glob(why.to_string()))?;
        Ok(Self {
            glob,
            by_name: !pattern.contains('/'),
        })
    }

    /// Whether the repo-relative `path` matches, read beneath the start `base`.
    fn matches(&self, path: &str, base: &str) -> bool {
        let beneath = if !base.is_empty()
            && let Some(rest) = path
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix('/'))
        {
            rest
        } else {
            path
        };
        let target = match beneath.rsplit_once('/') {
            Some((_, name)) if self.by_name => name,
            Some(_) | None => beneath,
        };
        self.glob.is_match(target)
    }
}

/// The note naming what a walk passed over and what stopped it; empty when nothing.
fn walk_note(walked: &Walked, extra: &[(usize, &str)]) -> String {
    let walk_counts = [
        (walked.links, "symlinks not followed"),
        (walked.unaddressable, "entries unreadable or not UTF-8"),
        (walked.disguised, "entries whose names can open .git"),
        (
            walked.unheeded,
            "ignore rules not honoured (malformed, too long or past a bound)",
        ),
    ];
    let passed: Vec<String> = extra
        .iter()
        .copied()
        .chain(walk_counts)
        .filter(|&(count, _)| count != 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
    let mut note = String::new();
    if !passed.is_empty() {
        let part = format!("\nskipped: {}", passed.join(", "));
        note.push_str(&part);
    }
    match walked.stopped {
        Some(Bound::Entries) => {
            let part =
                format!("\nstopped: the walk listed {MAX_ENTRIES} entries; name a narrower path");
            note.push_str(&part);
        }
        Some(Bound::Depth) => {
            let part =
                format!("\nstopped: directories deeper than {MAX_DEPTH} levels were not entered");
            note.push_str(&part);
        }
        Some(Bound::Cancelled) => note.push_str("\nstopped: the person cancelled"),
        Some(Bound::Work) => note.push_str(
            "\nstopped: the folder's ignore rules cost too much to match; name a narrower path",
        ),
        None => {}
    }
    note
}

/// The bound name of a walk's stop, for the report.
fn stop_name(walked: &Walked, bytes_spent: bool) -> Value {
    match (walked.stopped, bytes_spent) {
        (_, true) => json!("bytes"),
        (Some(Bound::Entries), false) => json!("entries"),
        (Some(Bound::Depth), false) => json!("depth"),
        (Some(Bound::Cancelled), false) => json!("cancelled"),
        (Some(Bound::Work), false) => json!("work"),
        (None, false) => Value::Null,
    }
}

/// The files beneath `root` that `glob` matches, sorted, with an exact total; the
/// walk stops once `cancelled` says so.
pub(crate) fn glob(
    root: &Path,
    glob: &Glob,
    cancelled: &dyn Fn() -> bool,
) -> Result<Found, Unsearched> {
    let matcher = PathGlob::new(&glob.pattern)?;
    let walked = walk(root, &glob.path, cancelled).map_err(Unsearched::Start)?;
    let base = normalized(&glob.path);
    let matched: Vec<String> = walked
        .files
        .iter()
        .filter(|path| matcher.matches(path, base))
        .map(|path| printable(path))
        .collect();
    let mut text = match matched.len() {
        0 => format!("no file matches among {} files", walked.files.len()),
        count => format!("{count} files match among {} files", walked.files.len()),
    };
    let mut shown: usize = 0;
    let mut body = String::new();
    for path in matched.iter().take(MAX_SHOWN_PATHS) {
        if body.len().saturating_add(path.len()).saturating_add(1) > SEARCH_ANSWER_BYTES {
            break;
        }
        body.push('\n');
        body.push_str(path);
        shown = shown.saturating_add(1);
    }
    if shown != matched.len() {
        let part = format!("; the first {shown} are shown, sorted by path");
        text.push_str(&part);
    }
    text.push_str(&body);
    text.push_str(&walk_note(&walked, &[]));
    let record = json!({
        "kind": "glob",
        "pattern": glob.pattern.as_str(),
        "path": glob.path.as_str(),
        "files": walked.files.len(),
        "matched": matched.len(),
        "shown": shown,
        "stopped": stop_name(&walked, false),
    });
    Ok(Found { text, record })
}

/// The regex `grep` asks for, under its bounds: its own text, case folded when
/// asked.
fn regex_of(grep: &Grep) -> Result<BoundedRegex, Unsearched> {
    if grep.pattern.is_empty() || grep.pattern.len() > MAX_PATTERN_BYTES {
        return Err(Unsearched::Regex(format!(
            "it must be 1 to {MAX_PATTERN_BYTES} bytes"
        )));
    }
    let source = if grep.ignore_case {
        format!("(?i){}", grep.pattern)
    } else {
        grep.pattern.clone()
    };
    let input =
        usize::try_from(SEARCH_FILE_BYTES).map_err(|why| Unsearched::Regex(why.to_string()))?;
    let config = PatternConfig::with_limits(
        MAX_PATTERN_BYTES.saturating_add(4),
        COMPILED_BYTES,
        NESTING,
        input,
        0,
    );
    Regex::with_config(&source, config).map_err(|why| Unsearched::Regex(why.message().to_owned()))
}

/// `line` as a grep shows it: whole when short, else a cut around `at`, its first
/// match, with each cut end marked.
fn shown_line(line: &str, at: usize) -> String {
    if line.len() <= MATCH_LINE_BYTES {
        return line.to_owned();
    }
    let start = line.floor_char_boundary(at.saturating_sub(MATCH_LEAD_BYTES));
    let rest = line.split_at(start).1;
    let kept = cut_at(rest, MATCH_LINE_BYTES);
    let head = if start != 0 { "…" } else { "" };
    let tail = if start.saturating_add(kept.len()) != line.len() {
        "…"
    } else {
        ""
    };
    format!("{head}{kept}{tail} [line of {} bytes]", line.len())
}

/// What a grep passed over while reading files.
#[derive(Debug, Default)]
struct Passed {
    /// Files with a NUL in their first bytes, or not UTF-8.
    binary: usize,
    /// Files over [`SEARCH_FILE_BYTES`].
    large: usize,
    /// Files that could not be opened or read.
    unreadable: usize,
}

/// What a grep has found so far: the lines it shows, a prefix of every matching
/// line in path and line order, and exact totals past them.
#[derive(Debug, Default)]
struct Hits {
    /// The shown lines, each after a line end.
    body: String,
    /// Lines shown.
    shown: usize,
    /// Whether the answer is full: no later line is shown.
    full: bool,
    /// Matching lines in all.
    total: usize,
    /// Files with a matching line.
    files: usize,
    /// Each file with lines not shown, and how many.
    more: Vec<(String, usize)>,
}

impl Hits {
    /// Takes the matching lines of the redacted `text` of `path`.
    fn take(&mut self, regex: &BoundedRegex, path: &str, text: &str) {
        let mut in_file: usize = 0;
        let mut shown_here: usize = 0;
        for (index, line) in text.lines().enumerate() {
            let Ok(Some(found)) = regex.find(line) else {
                continue;
            };
            in_file = in_file.saturating_add(1);
            if self.full || self.shown >= MAX_SHOWN_MATCHES {
                continue;
            }
            let number = index.saturating_add(1);
            let row = format!("\n{path}:{number}: {}", shown_line(line, found.start));
            if self.body.len().saturating_add(row.len()) > SEARCH_ANSWER_BYTES {
                // No later line is shown either, so what is shown stays the first
                // lines in order and the totals stay exact.
                self.full = true;
                continue;
            }
            self.body.push_str(&row);
            self.shown = self.shown.saturating_add(1);
            shown_here = shown_here.saturating_add(1);
        }
        if in_file != 0 {
            self.files = self.files.saturating_add(1);
            self.total = self.total.saturating_add(in_file);
            if shown_here != in_file {
                self.more
                    .push((path.to_owned(), in_file.saturating_sub(shown_here)));
            }
        }
    }

    /// The answer: the summary, the shown lines, then the files whose lines are not
    /// shown, with their counts.
    fn answer(&self, searched: usize) -> String {
        let mut text = match self.total {
            0 => format!("no match in {searched} files searched"),
            total => format!(
                "{total} matching lines in {} files ({searched} files searched)",
                self.files
            ),
        };
        if self.shown != self.total {
            let part = format!(
                "; the first {} are shown, sorted by path and line",
                self.shown
            );
            text.push_str(&part);
        }
        text.push_str(&self.body);
        if !self.more.is_empty() {
            let mut named: Vec<String> = Vec::new();
            let mut bytes: usize = 0;
            for &(ref path, count) in self.more.iter().take(MAX_MORE_FILES) {
                let entry = format!("{path} ({count})");
                bytes = bytes.saturating_add(entry.len()).saturating_add(2);
                if bytes > MORE_FILES_BYTES {
                    break;
                }
                named.push(entry);
            }
            let part = format!("\nnot shown: {}", named.join(", "));
            text.push_str(&part);
            if self.more.len() != named.len() {
                let rest = self.more.len().saturating_sub(named.len());
                let part = format!(" and {rest} more files");
                text.push_str(&part);
            }
        }
        text
    }
}

/// The text of the file `path` beneath `root` when a grep searches it, or the
/// count in `passed` it adds to instead; `spent` grows by the bytes read.
fn searchable(root: &Path, path: &str, passed: &mut Passed, spent: &mut u64) -> Option<String> {
    let read = open_regular(root, Path::new(path), |_| Ok(()))
        .and_then(|(_, file)| read_open(&file, SEARCH_FILE_BYTES, || Ok(())));
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(ReadFault::TooLarge { .. }) => {
            passed.large = passed.large.saturating_add(1);
            return None;
        }
        Err(_) => {
            passed.unreadable = passed.unreadable.saturating_add(1);
            return None;
        }
    };
    *spent = match u64::try_from(bytes.len()) {
        Ok(read) => spent.saturating_add(read),
        Err(_wider_than_u64) => u64::MAX,
    };
    if bytes.iter().take(SNIFF_BYTES).any(|byte| *byte == 0) {
        passed.binary = passed.binary.saturating_add(1);
        return None;
    }
    if let Ok(text) = String::from_utf8(bytes) {
        Some(text)
    } else {
        passed.binary = passed.binary.saturating_add(1);
        None
    }
}

/// Every line beneath `root` that `grep` matches, each file redacted by `observe`
/// before it is matched and the answer again after; sorted by path then line, with
/// exact totals. It stops once `cancelled` says so.
pub(crate) fn grep(
    root: &Path,
    grep: &Grep,
    observe: &dyn Fn(&str) -> String,
    cancelled: &dyn Fn() -> bool,
) -> Result<Found, Unsearched> {
    let regex = regex_of(grep)?;
    let include = grep.include.as_deref().map(PathGlob::new).transpose()?;
    let walked = walk(root, &grep.path, cancelled).map_err(Unsearched::Start)?;
    let base = normalized(&grep.path);
    let mut stopped = false;
    let mut passed = Passed::default();
    let mut hits = Hits::default();
    let mut spent: u64 = 0;
    let mut bytes_spent = false;
    let mut searched: usize = 0;
    for path in &walked.files {
        if include
            .as_ref()
            .is_some_and(|include| !include.matches(path, base))
        {
            continue;
        }
        if cancelled() {
            stopped = true;
            break;
        }
        if spent >= SEARCH_BYTES {
            bytes_spent = true;
            break;
        }
        if let Some(text) = searchable(root, path, &mut passed, &mut spent) {
            searched = searched.saturating_add(1);
            hits.take(&regex, &printable(path), &observe(&text));
        }
    }
    let mut text = hits.answer(searched);
    text.push_str(&walk_note(
        &walked,
        &[
            (passed.binary, "binary files"),
            (passed.large, "files over 256 KiB"),
            (passed.unreadable, "files unreadable"),
        ],
    ));
    if bytes_spent {
        let part = format!(
            "\nstopped: the search read {} MiB; name a narrower path or include",
            SEARCH_BYTES >> 20
        );
        text.push_str(&part);
    }
    if stopped && walked.stopped.is_none() {
        text.push_str("\nstopped: the person cancelled");
    }
    // A path is the tree's, not the model's: it is masked like any line it shows.
    let text = observe(&text);
    let record = json!({
        "kind": "grep",
        "pattern": grep.pattern.as_str(),
        "path": grep.path.as_str(),
        "include": grep.include.as_deref(),
        "ignore_case": grep.ignore_case,
        "searched": searched,
        "files_matched": hits.files,
        "matches": hits.total,
        "shown": hits.shown,
        "stopped": if stopped { json!("cancelled") } else { stop_name(&walked, bytes_spent) },
    });
    Ok(Found { text, record })
}

/// `path` as a search shows it: each control character escaped, so a name with a
/// line end cannot pass for a row of the answer.
fn printable(path: &str) -> String {
    if path.chars().any(char::is_control) {
        path.chars()
            .map(|scalar| {
                if scalar.is_control() {
                    scalar.escape_default().to_string()
                } else {
                    scalar.to_string()
                }
            })
            .collect()
    } else {
        path.to_owned()
    }
}

/// `path` as a proposal names it: `.` for the root.
fn shown_path(path: &str) -> &str {
    if matches!(path.trim_end_matches('/'), "" | ".") {
        "."
    } else {
        path
    }
}

/// What the person approves for a read: the path, and the window when it is not
/// the file from its start.
pub(crate) fn read_proposal(path: &str, span: Span) -> String {
    if span == Span::WHOLE {
        format!("read {path}")
    } else {
        format!(
            "read {path} from line {} for {} lines",
            span.offset, span.limit
        )
    }
}

/// What the person approves for a grep: the pattern, where, and how.
pub(crate) fn grep_proposal(grep: &Grep) -> String {
    let mut said = format!("grep {} in {}", grep.pattern, shown_path(&grep.path));
    if let Some(ref include) = grep.include {
        let part = format!(" including {include}");
        said.push_str(&part);
    }
    if grep.ignore_case {
        said.push_str(" ignoring case");
    }
    said
}

/// What the person approves for a glob: the pattern and where.
pub(crate) fn glob_proposal(glob: &Glob) -> String {
    format!("glob {} in {}", glob.pattern, shown_path(&glob.path))
}

/// Seeded simulations of the window, the walk and both searches (larry#948).
#[cfg(test)]
#[path = "sim_search.rs"]
mod sim;

/// The searches against a tree another program changes (larry#1068).
#[cfg(test)]
#[path = "sim_search_hostile.rs"]
mod hostile;
