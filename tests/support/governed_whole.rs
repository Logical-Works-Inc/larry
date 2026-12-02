//! A governed document read whole: its index, then each part under its directory in path order,
//! each part's frontmatter dropped, and every nested continuation line joined back onto the line
//! it continues (larry#871). A line past 400 characters continues on nested `- ` lines, and
//! neither the checklist nor the invariants hold a nested bullet of their own, so the joined
//! text holds each rule and each checklist line on one line again. Included by path into
//! `tests/ship_checklist.rs`, `tests/adr_numbers.rs`, `tests/invariant_cites.rs` and the
//! governance unit tests.

use std::error::Error;
use std::fs;
use std::path::Path;

/// More parts than this under one directory is refused before any is read.
const MAX_PARTS: usize = 256;

/// The text after a part's frontmatter envelope, or all of it without one.
fn body(text: &str) -> &str {
    let after = text.strip_prefix("---\n").and_then(|rest| {
        rest.find("\n---\n")
            .and_then(|end| rest.get(end.saturating_add(5)..))
    });
    match after {
        Some(rest) => rest,
        None => text,
    }
}

/// `text` with each line that starts with whitespace and `- ` joined onto the line before it.
pub(crate) fn joined(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let trimmed = line.trim_start();
        let continues = trimmed.len() < line.len() && trimmed.starts_with("- ") && !out.is_empty();
        match trimmed.strip_prefix("- ").filter(|_| continues) {
            Some(rest) => {
                if out.ends_with('\n') {
                    out.pop();
                }
                out.push(' ');
                out.push_str(rest);
            }
            None => out.push_str(line),
        }
        out.push('\n');
    }
    out
}

/// The index at `index`, then every `.md` part under `parts`, both relative to `root`, joined.
pub(crate) fn whole(root: &Path, index: &str, parts: &str) -> Result<String, Box<dyn Error>> {
    let mut text = fs::read_to_string(root.join(index))?;
    let mut names = Vec::new();
    for entry in fs::read_dir(root.join(parts))? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "md") {
            names.push(path);
        }
        if names.len() > MAX_PARTS {
            return Err(format!("{parts} holds over {MAX_PARTS} parts").into());
        }
    }
    names.sort();
    for name in names {
        let part = fs::read_to_string(&name)?;
        text.push_str(body(&part));
    }
    Ok(joined(&text))
}
