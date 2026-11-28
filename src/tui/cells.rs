//! The transcript's entries and the lines each paints (larry#239), in the Codex
//! TUI's vocabulary: `› ` for what the person typed, `• Ran` with an `└` output
//! tail for a command, `• ` for the model's summary, `■ ` for a notice. Every
//! text here came from a model, a command or a paste, and is sanitized before
//! it becomes a span.

use super::style::{Line, Span, Style, ellipsize, sanitize, text_width, wrap};
use lgwks_std::json::{Deserialize, Serialize};

/// Output lines a finished command shows under it; the rest is counted.
pub(crate) const OUTPUT_TAIL: usize = 5;

/// Most characters one kept output row holds; a row draws at most the chat column's width,
/// and the artifact pane keeps the same bound (`super::pane::ROW_CHARS`), so a large output
/// costs a bounded number of bytes (larry#337).
pub(crate) const MAX_TAIL_CHARS: usize = 512;

/// One transcript entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(crate) enum Entry {
    /// The welcome box: version, model and directory.
    Header(Header),
    /// What the person asked for.
    User(String),
    /// A command that ran: its text, its status line and the output it printed.
    Ran {
        /// The command.
        command: String,
        /// `exit status 0`, `timed out…`, as the model was shown it.
        status: String,
        /// The output lines drawn under it: the last [`OUTPUT_TAIL`], each at most
        /// [`MAX_TAIL_CHARS`] characters.
        output: Vec<String>,
        /// Output lines the entry did not keep.
        hidden: usize,
        /// Whether it exited 0.
        passed: bool,
    },
    /// A command the person declined; it never ran.
    Declined(String),
    /// The model's summary at the end of a task.
    Said(String),
    /// A notice: a refusal, a stop, a hint.
    Notice(Style, String),
    /// Lines a slash command printed.
    Info(Vec<String>),
}

/// What the welcome box shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(crate) struct Header {
    /// Larry's version.
    pub(crate) version: String,
    /// The model the next task goes to, or why there is none.
    pub(crate) model: Result<String, String>,
    /// The working directory, `~` for home.
    pub(crate) directory: String,
    /// Why tasks cannot run commands here, when they cannot.
    pub(crate) blocked: Option<String>,
}

/// The status line and the output lines of one observation: `status`, then
/// `stdout:` and its text, then `stderr:` and its text (`executor::session`).
pub(crate) fn split_observation(observation: &str) -> (String, Vec<String>) {
    let clean = sanitize(observation, true);
    let (status, rest) = match clean.split_once('\n') {
        Some((status, rest)) => (status.to_owned(), rest),
        None => (clean.clone(), ""),
    };
    let body = match rest.strip_prefix("stdout:\n") {
        Some(body) => body,
        None => rest,
    };
    let (stdout, stderr) = match (
        body.rsplit_once("\nstderr:\n"),
        body.strip_suffix("\nstderr:"),
    ) {
        (Some((out, err)), _) => (out, err),
        (None, Some(out)) => (out, ""),
        (None, None) => (body, ""),
    };
    let lines = stdout
        .lines()
        .chain(stderr.lines())
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect();
    (status, lines)
}

/// `text` split into its lines, each wrapped to `width` after `first` (row
/// one) and `rest` (every later row).
fn paragraph(text: &str, style: Style, width: usize, first: &Line, rest: &Line) -> Vec<Line> {
    let clean = sanitize(text, true);
    let mut out = Vec::new();
    for (index, line) in clean.split('\n').enumerate() {
        let lead = if index == 0 { first } else { rest };
        out.extend(wrap(&[Span::new(line, style)], width, lead, rest));
    }
    out
}

/// The welcome box, as wide as `width` allows up to 56 cells.
fn header_lines(header: &Header, width: usize) -> Vec<Line> {
    let inner = width.min(56).saturating_sub(4);
    let rule: String = "─".repeat(inner.saturating_add(2));
    // Each row holds exactly `inner` cells: a label wider than a narrow box is cut too.
    let row = |spans: Line| -> Line {
        let mut room = inner;
        let mut line = vec![Span::new("│ ", Style::MUTED)];
        for span in spans {
            let cells = text_width(&span.text);
            if cells <= room {
                room = room.saturating_sub(cells);
                line.push(span);
            } else {
                line.push(Span::new(ellipsize(&span.text, room), span.style));
                room = 0;
                break;
            }
        }
        line.push(Span::new(" ".repeat(room), Style::PLAIN));
        line.push(Span::new(" │", Style::MUTED));
        line
    };
    let fit =
        |text: &str, label: usize| ellipsize(&sanitize(text, false), inner.saturating_sub(label));
    let model = match header.model {
        Ok(ref model) => Span::new(fit(model, 11), Style::PLAIN),
        Err(ref why) => Span::new(fit(why, 11), Style::WARN),
    };
    let mut out = vec![
        vec![Span::new(format!("╭{rule}╮"), Style::MUTED)],
        row(vec![
            Span::new(">_ ", Style::ACCENT.bold()),
            Span::new("Larry", Style::PLAIN.bold()),
            Span::new(fit(&format!(" (v{})", header.version), 8), Style::MUTED),
        ]),
        row(Vec::new()),
        row(vec![Span::new("model:     ", Style::MUTED), model]),
        row(vec![
            Span::new("directory: ", Style::MUTED),
            Span::new(fit(&header.directory, 11), Style::PLAIN),
        ]),
        vec![Span::new(format!("╰{rule}╯"), Style::MUTED)],
    ];
    if let Some(ref blocked) = header.blocked {
        let mark = vec![Span::new("■ ", Style::WARN)];
        let indent = vec![Span::new("  ", Style::PLAIN)];
        out.extend(paragraph(blocked, Style::WARN, width, &mark, &indent));
    }
    out
}

impl Entry {
    /// A finished command from its parts: the status, the last [`OUTPUT_TAIL`] output lines,
    /// each at most [`MAX_TAIL_CHARS`] characters, and how many lines the entry did not keep,
    /// so a large output costs a bounded number of bytes (larry#337).
    pub(crate) fn ran(command: String, status: &str, output: Vec<String>, passed: bool) -> Self {
        let start = output.len().saturating_sub(OUTPUT_TAIL);
        Self::Ran {
            command,
            status: cut(status),
            output: output
                .into_iter()
                .skip(start)
                .map(|line| cut(&line))
                .collect(),
            hidden: start,
            passed,
        }
    }

    /// The lines this entry paints in a column `width` cells wide.
    pub(crate) fn lines(&self, width: usize) -> Vec<Line> {
        let rows = self.wrapped(width);
        #[cfg(test)]
        wrap_count::add(rows.len());
        rows
    }

    /// [`Entry::lines`], uncounted.
    fn wrapped(&self, width: usize) -> Vec<Line> {
        let indent = vec![Span::new("  ", Style::PLAIN)];
        match *self {
            Self::Header(ref header) => header_lines(header, width),
            Self::User(ref text) => {
                let mark = vec![Span::new("› ", Style::ACCENT.bold())];
                paragraph(text, Style::PLAIN, width, &mark, &indent)
            }
            Self::Ran {
                ref command,
                ref status,
                ref output,
                hidden,
                passed,
            } => ran_lines(command, status, output, hidden, passed, width),
            Self::Declined(ref command) => {
                let mark = vec![
                    Span::new("• ", Style::WARN),
                    Span::new("Declined ", Style::WARN.bold()),
                ];
                paragraph(command, Style::MUTED, width, &mark, &indent)
            }
            Self::Said(ref text) => {
                let mark = vec![Span::new("• ", Style::PLAIN)];
                paragraph(text, Style::PLAIN, width, &mark, &indent)
            }
            Self::Notice(style, ref text) => {
                let mark = vec![Span::new("■ ", style)];
                paragraph(text, style, width, &mark, &indent)
            }
            Self::Info(ref rows) => rows
                .iter()
                .flat_map(|row| paragraph(row, Style::MUTED, width, &indent, &indent))
                .collect(),
        }
    }
}

/// `text` cut to [`MAX_TAIL_CHARS`] characters.
fn cut(text: &str) -> String {
    text.chars().take(MAX_TAIL_CHARS).collect()
}

/// The lines of a finished command: `• Ran <command>`, then its status when it
/// failed, then the last [`OUTPUT_TAIL`] output lines, each cut to one row, and the count
/// of the lines its entry did not keep.
fn ran_lines(
    command: &str,
    status: &str,
    output: &[String],
    hidden: usize,
    passed: bool,
    width: usize,
) -> Vec<Line> {
    let dot = if passed { Style::GOOD } else { Style::BAD };
    let mark = vec![Span::new("• ", dot), Span::new("Ran ", Style::PLAIN.bold())];
    let indent = vec![Span::new("  ", Style::PLAIN)];
    let mut out = paragraph(command, Style::PLAIN, width, &mark, &indent);
    let room = width.saturating_sub(4);
    let mut tail: Vec<Line> = Vec::new();
    if !passed {
        tail.push(vec![Span::new(ellipsize(status, room), Style::BAD)]);
    }
    if hidden > 0 {
        tail.push(vec![Span::new(format!("… +{hidden} lines"), Style::MUTED)]);
    }
    for line in output {
        tail.push(vec![Span::new(ellipsize(line, room), Style::MUTED)]);
    }
    if tail.is_empty() {
        tail.push(vec![Span::new("(no output)", Style::MUTED)]);
    }
    for (index, mut line) in tail.into_iter().enumerate() {
        let lead = if index == 0 { "  └ " } else { "    " };
        line.insert(0, Span::new(lead, Style::MUTED));
        out.push(line);
    }
    out
}

/// The wrap work of the thread a test paints on (larry#523): every entry wrapped and the rows
/// it made, so a sim states what a paint cost without a clock.
#[cfg(test)]
pub(crate) mod wrap_count {
    use std::cell::Cell;

    thread_local! {
        static ENTRIES: Cell<usize> = const { Cell::new(0) };
        static ROWS: Cell<usize> = const { Cell::new(0) };
    }

    /// One entry was wrapped into `rows` rows.
    pub(super) fn add(rows: usize) {
        ENTRIES.set(ENTRIES.get().saturating_add(1));
        ROWS.set(ROWS.get().saturating_add(rows));
    }

    /// The entries wrapped and rows made since the last call.
    pub(crate) fn take() -> (usize, usize) {
        (ENTRIES.replace(0), ROWS.replace(0))
    }
}
