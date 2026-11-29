//! The one reading of git's unified diff, line by line: the terminal pane colours with it and a
//! receipt's proof strength counts changed lines with it (larry#710, ADR 0179).
//!
//! Source: the unified format as `git diff` writes it (git-diff, "Generating patch text").

/// What one line of the diff is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffLine<'text> {
    /// `diff --git`: the next file starts; the rest of the line names it.
    File(&'text str),
    /// `+++`: the file's name after the change, when git wrote it unquoted and it still exists.
    NewName(Option<&'text str>),
    /// Any other line before a file's first hunk.
    Header,
    /// `@@`: a hunk starts.
    Hunk,
    /// An added line, with the number it has after the change.
    Added(u64),
    /// A removed line.
    Removed,
    /// A `\` note, such as a missing newline at the end of a file.
    Note,
    /// A line both sides hold.
    Context,
}

/// Reads a diff in order: before a file's first `@@` every line is header; inside a hunk the
/// first byte decides, so a removed line that reads `--- x` is removed and the real header is
/// not.
#[derive(Debug, Default)]
pub(crate) struct DiffReader {
    /// Whether a hunk is open.
    in_hunk: bool,
    /// The number the next line of the new side has.
    next: u64,
}

impl DiffReader {
    /// What `line` is, given every line read before it.
    pub(crate) fn read<'text>(&mut self, line: &'text str) -> DiffLine<'text> {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            self.in_hunk = false;
            return DiffLine::File(rest);
        }
        if line.starts_with("@@") {
            self.in_hunk = true;
            // A header this reader cannot read numbers its lines from 0, which no file has.
            let Some(start) = new_start(line) else {
                self.next = 0;
                return DiffLine::Hunk;
            };
            self.next = start;
            return DiffLine::Hunk;
        }
        if !self.in_hunk {
            return match line.strip_prefix("+++ ") {
                Some(name) => DiffLine::NewName(name.trim_end_matches('\t').strip_prefix("b/")),
                None => DiffLine::Header,
            };
        }
        match line.as_bytes().first() {
            Some(&b'+') => {
                let number = self.next;
                self.next = self.next.saturating_add(1);
                DiffLine::Added(number)
            }
            Some(&b'-') => DiffLine::Removed,
            Some(&b'\\') => DiffLine::Note,
            Some(_) | None => {
                self.next = self.next.saturating_add(1);
                DiffLine::Context
            }
        }
    }
}

/// The first new-side line number of `@@ -a,b +c,d @@`, or `None` when the header holds no
/// whole number there.
fn new_start(header: &str) -> Option<u64> {
    let (_, new) = header.split_once(" +")?;
    let digits = new.split([',', ' ']).next()?;
    if digits.is_empty() {
        return None;
    }
    digits.chars().try_fold(0_u64, |start, character| {
        let digit = character.to_digit(10)?;
        start.checked_mul(10)?.checked_add(u64::from(digit))
    })
}

#[cfg(test)]
mod tests {
    use super::{DiffLine, DiffReader};

    /// Every line of a two-file diff reads as git means it: header lines before a hunk, a
    /// removed `---` line inside one, new-side numbers over added and context lines only, and a
    /// deleted file with no new name (git-diff, "Generating patch text").
    #[test]
    fn a_unified_diff_reads_line_by_line() {
        let diff = [
            "diff --git a/x y.rs b/x y.rs",
            "index 1..2 100644",
            "--- a/x y.rs",
            "+++ b/x y.rs\t",
            "@@ -3,3 +7,3 @@ fn f()",
            " same",
            "--- a removed rule",
            "+++ an added rule",
            "\\ No newline at end of file",
            "+tail",
            "diff --git a/gone b/gone",
            "+++ /dev/null",
            "@@ -1 +0,0 @@",
            "-bye",
            "diff --git a/q b/q",
            "+++ \"b/q\\ttab\"",
            "@@ bad header",
            "+x",
        ];
        let mut reader = DiffReader::default();
        let read: Vec<DiffLine<'_>> = diff.iter().map(|line| reader.read(line)).collect();
        assert_eq!(
            read,
            [
                DiffLine::File("a/x y.rs b/x y.rs"),
                DiffLine::Header,
                DiffLine::Header,
                DiffLine::NewName(Some("x y.rs")),
                DiffLine::Hunk,
                DiffLine::Context,
                DiffLine::Removed,
                DiffLine::Added(8),
                DiffLine::Note,
                DiffLine::Added(9),
                DiffLine::File("a/gone b/gone"),
                DiffLine::NewName(None),
                DiffLine::Hunk,
                DiffLine::Removed,
                DiffLine::File("a/q b/q"),
                DiffLine::NewName(None),
                DiffLine::Hunk,
                DiffLine::Added(0),
            ]
        );
    }
}
