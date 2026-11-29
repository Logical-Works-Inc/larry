//! What `/init` reads from a folder and the `AGENTS.md` it proposes from it (larry#684). Every
//! line it writes is a fixed word: no text of the folder reaches the file, which a later agent
//! reads and may run (CWE-74). `AGENTS.md` is read through the one bounded reader that follows
//! no link (`crate::governance::read`, CWE-59).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use lgwks_macros::Error;

use crate::governance::read::{ReadFault, read_bounded};

/// The file `/init` proposes.
pub(super) const FILE: &str = "AGENTS.md";
/// Longest file read, in bytes.
pub(super) const MAX_READ_BYTES: u64 = 262_144;

/// File extensions and the language each names. `.h` is placed by what else the folder holds.
const LANGUAGES: [(&str, &str); 23] = [
    ("c", "C"),
    ("cc", "C++"),
    ("cpp", "C++"),
    ("cxx", "C++"),
    ("hh", "C++"),
    ("hpp", "C++"),
    ("rs", "Rust"),
    ("go", "Go"),
    ("ts", "TypeScript"),
    ("tsx", "TypeScript"),
    ("js", "JavaScript"),
    ("jsx", "JavaScript"),
    ("mjs", "JavaScript"),
    ("cjs", "JavaScript"),
    ("py", "Python"),
    ("java", "Java"),
    ("kt", "Kotlin"),
    ("swift", "Swift"),
    ("rb", "Ruby"),
    ("php", "PHP"),
    ("cs", "C#"),
    ("sh", "Shell"),
    ("sql", "SQL"),
];

/// Why `/init` proposed nothing. Each text opens with the file, so the person reads it first.
#[derive(Debug, Error)]
#[non_exhaustive]
pub(super) enum ScaffoldError {
    /// A file `/init` reads, or a folder on its way, is a symbolic link.
    #[error("{0} is a symbolic link; /init follows no link.")]
    Link(String),
    /// A file `/init` reads is a directory, a pipe or a device.
    #[error("{0} is not a regular file; /init reads only files.")]
    NotAFile(String),
    /// A file `/init` reads is past [`MAX_READ_BYTES`].
    #[error("{path} is {bytes} bytes; /init reads at most 262144.")]
    TooLarge {
        /// The file.
        path: String,
        /// Its length.
        bytes: u64,
    },
    /// `AGENTS.md` is not text, so it cannot be added to.
    #[error("AGENTS.md is not UTF-8 text; /init does not rewrite it.")]
    NotText(#[source] std::string::FromUtf8Error),
    /// Git ignores `AGENTS.md` here, so no change to it can be shown.
    #[error("{0} is ignored by git here, so no change to it can be shown.")]
    Ignored(String),
    /// The operating system refused the read.
    #[error("{path} could not be read: {cause}")]
    Unreadable {
        /// The file.
        path: String,
        /// The refusal.
        #[source]
        cause: io::Error,
    },
}

/// The bytes of the regular file `relative` under `root`, `None` when there is none.
fn read(root: &Path, relative: &Path) -> Result<Option<Vec<u8>>, ScaffoldError> {
    let path = relative.display().to_string();
    match read_bounded(root, relative, MAX_READ_BYTES) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(ReadFault::Missing(_)) => Ok(None),
        Err(ReadFault::Symlink) => Err(ScaffoldError::Link(path)),
        Err(ReadFault::NotRegular { .. }) => Err(ScaffoldError::NotAFile(path)),
        Err(ReadFault::TooLarge { bytes }) => Err(ScaffoldError::TooLarge { path, bytes }),
        Err(ReadFault::Unreadable(cause)) => Err(ScaffoldError::Unreadable { path, cause }),
    }
}

/// The languages of `files`, the most files first, then by name.
fn languages<'a>(files: impl IntoIterator<Item = &'a PathBuf>) -> Vec<String> {
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    let mut headers = 0_usize;
    for file in files {
        let Some(extension) = file.extension().and_then(|text| text.to_str()) else {
            continue;
        };
        if extension == "h" {
            headers = headers.saturating_add(1);
        }
        if let Some(&(_, language)) = LANGUAGES.iter().find(|entry| entry.0 == extension) {
            let seen = count.entry(language).or_default();
            *seen = seen.saturating_add(1);
        }
    }
    if headers > 0 {
        let owner = if count.contains_key("C++") {
            "C++"
        } else {
            "C"
        };
        let seen = count.entry(owner).or_default();
        *seen = seen.saturating_add(headers);
    }
    let mut ranked: Vec<(&str, usize)> = count.into_iter().collect();
    // A stable sort keeps the map's name order between equal counts.
    ranked.sort_by_key(|&(_, seen)| std::cmp::Reverse(seen));
    ranked
        .into_iter()
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// One section: its heading, then a line for each of `items`.
fn section(name: &'static str, items: &[String]) -> (&'static str, String) {
    let mut body = format!("## {name}\n\n");
    if items.is_empty() {
        body.push_str("- none found\n");
    }
    for item in items {
        let line = format!("- {item}\n");
        body.push_str(&line);
    }
    (name, body)
}

/// The heading titles of `text` outside fenced code, lowercase, and the fence left open.
fn headings(text: &str) -> (BTreeSet<String>, Option<&str>) {
    let mut found = BTreeSet::new();
    let mut open: Option<&str> = None;
    for line in text.lines() {
        let line = line.trim_start();
        let marks = |mark: char| line.chars().take_while(|&ch| ch == mark).count();
        let run = marks('`').max(marks('~'));
        if let Some(fence) = open {
            // A fence closes on its own mark, at least as long, with nothing after it.
            if line.starts_with(fence) && line.trim_end().chars().all(|ch| fence.contains(ch)) {
                open = None;
            }
        } else if run >= 3 {
            open = line.get(..run);
        } else if line.starts_with('#') {
            let title = line.trim_start_matches('#').trim().trim_end_matches('#');
            found.insert(title.trim().to_ascii_lowercase());
        }
    }
    (found, open)
}

/// `existing` with each section it has no heading for added at its end, none of its own bytes
/// changed; a new file when there is none; `None` when nothing is missing.
fn merged(existing: Option<&str>, sections: &[(&str, String)]) -> Option<String> {
    let Some(text) = existing else {
        let bodies: Vec<&str> = sections.iter().map(|entry| entry.1.as_str()).collect();
        return Some(format!("# {FILE}\n\n{}", bodies.join("\n")));
    };
    let (present, fence) = headings(text);
    let missing: Vec<&(&str, String)> = sections
        .iter()
        .filter(|entry| !present.contains(&entry.0.to_ascii_lowercase()))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut whole = text.to_owned();
    if !whole.is_empty() && !whole.ends_with('\n') {
        whole.push_str(end);
    }
    if let Some(fence) = fence {
        // Left open, the fence would take the new sections in as code.
        whole.push_str(fence);
        whole.push_str(end);
    }
    for entry in missing {
        if !whole.is_empty() {
            whole.push_str(end);
        }
        whole.push_str(&entry.1.replace('\n', end));
    }
    Some(whole)
}

/// Reads the copy `tree` of the folder `origin` and returns the whole `AGENTS.md` `/init`
/// proposes, `None` when the one there already has every section. `listed` is every file of the
/// folder and `tracked` those git tracks: languages come from the tracked files (from all of
/// them when git tracks none).
///
/// # Errors
///
/// [`ScaffoldError`] for a file `/init` has to read and cannot; nothing is proposed then.
pub(super) fn scaffold(
    origin: &Path,
    tree: &Path,
    listed: &[PathBuf],
    tracked: &[PathBuf],
) -> Result<Option<String>, ScaffoldError> {
    let existing = match read(tree, Path::new(FILE))? {
        Some(bytes) => Some(String::from_utf8(bytes).map_err(ScaffoldError::NotText)?),
        None => None,
    };
    // A file the copy left out because git ignores it is not a file that is not there.
    if existing.is_none()
        && let Ok(there) = std::fs::symlink_metadata(origin.join(FILE))
    {
        return Err(if there.is_symlink() {
            ScaffoldError::Link(String::from(FILE))
        } else {
            ScaffoldError::Ignored(String::from(FILE))
        });
    }
    let counted = if tracked.is_empty() { listed } else { tracked };
    // A link is not a source file of its own, and a file the person deleted is not in the copy.
    let sources = counted.iter().filter(
        |file| matches!(std::fs::symlink_metadata(tree.join(file)), Ok(meta) if meta.is_file()),
    );
    let sections = [section("Languages", &languages(sources))];
    Ok(merged(existing.as_deref(), &sections))
}

/// Seeded simulations of the reading rules.
#[cfg(test)]
#[path = "sim_scaffold.rs"]
mod sim;
