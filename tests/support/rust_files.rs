//! Every `.rs` file under the directories a check names, bounded. Included by path into
//! `tests/adr_numbers.rs` and `tests/nextest_priority.rs`.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

/// More directory entries than this under the roots is a tree the walk refuses.
const MAX_SOURCE_ENTRIES: usize = 20_000;

/// `path` below `root` as the documents spell it, `/` between its parts on every system.
pub(crate) fn below(root: &Path, path: &Path) -> Result<String, Box<dyn Error>> {
    let below = path.strip_prefix(root)?.to_string_lossy();
    Ok(below.replace(std::path::MAIN_SEPARATOR, "/"))
}

/// Every `.rs` file under `roots`, skipping `target` and symbolic links, sorted, refused past
/// the bound.
pub(crate) fn rust_files(roots: Vec<PathBuf>) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut out = Vec::new();
    let mut open = roots;
    let mut seen = 0_usize;
    while let Some(directory) = open.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            seen = seen.saturating_add(1);
            if seen > MAX_SOURCE_ENTRIES {
                return Err(format!("more than {MAX_SOURCE_ENTRIES} source entries").into());
            }
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() && entry.file_name() != "target" {
                open.push(path);
            } else if !kind.is_dir()
                && !kind.is_symlink()
                && path.extension().is_some_and(|ext| ext == "rs")
            {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}
