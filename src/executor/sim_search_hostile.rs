//! A search against another program that changes the tree under it (larry#1068): a folder behind a
//! link, one swapped for a link while the walk holds its parent, a file held shut, a path past 260
//! characters and the spellings Windows reads as one name.
//! Source: CWE-59 and CWE-367. Requirement: no answer holds a byte or a name from outside the
//! tree, and what could not be read is counted.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use super::{Grep, grep};
use crate::executor::search_walk::{Unwalkable, walk};
use crate::executor::sim_tree::{Scratch, scratch};
use crate::os_names::{link_dir, while_shut};
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Writes `text` at the repo-relative `path` under `root`, making its directories.
fn put(root: &Path, path: &str, text: &str) -> Result<(), SimError> {
    let at: PathBuf = root.join(path.split('/').collect::<PathBuf>());
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(at, text)?;
    Ok(())
}

/// A tree with `needle` in `sub/a.txt` and `top.txt`, beside a folder with a secret `needle`.
fn guarded(label: &str) -> Result<(Scratch, PathBuf, PathBuf), SimError> {
    let base = scratch(label)?;
    put(&base, "tree/sub/a.txt", "needle inside\n")?;
    put(&base, "tree/top.txt", "needle inside\n")?;
    put(&base, "outside/secret.txt", "needle secret\n")?;
    let (tree, outside) = (base.join("tree"), base.join("outside"));
    Ok((base, tree, outside))
}

/// The text a grep for `needle` beneath `root` answers, polling `cancelled`.
fn found(root: &Path, cancelled: &dyn Fn() -> bool) -> Result<String, String> {
    let asked = Grep {
        pattern: String::from("needle"),
        path: String::new(),
        include: None,
        ignore_case: false,
    };
    grep(root, &asked, &|text: &str| text.to_owned(), cancelled)
        .map(|found| found.text)
        .map_err(|why| why.to_string())
}

/// A link to a folder outside is counted and never entered, and no search starts in it. On
/// Windows it is a junction, which any user may make.
#[test]
fn sim_a_search_never_enters_a_linked_folder() -> TestResult {
    let (_base, tree, outside) = guarded("search-link")?;
    link_dir(&outside, tree.join("link"))?;
    let walked = walk(&tree, "", &|| false).map_err(|why| format!("{why:?}"))?;
    assert_eq!(walked.files, ["sub/a.txt", "top.txt"]);
    assert_eq!(walked.links, 1, "{walked:?}");
    let text = found(&tree, &|| false)?;
    assert!(!text.contains("secret"), "{text}");
    for start in ["link", "link/secret.txt"] {
        let refused = walk(&tree, start, &|| false);
        assert!(
            matches!(refused, Err(Unwalkable::Outside(_))),
            "{refused:?}"
        );
    }
    Ok(())
}

/// CWE-367: at each step of a grep in turn, the folder is swapped for a link to one outside. No
/// answer holds the secret, whichever step the swap came at.
#[test]
fn sim_a_folder_swapped_during_a_grep_leaks_nothing() -> TestResult {
    let swapped = Cell::new(0_usize);
    // A grep of this tree polls fewer times than this.
    for at in 0..12_usize {
        let (_base, tree, outside) = guarded("search-swap")?;
        let (sub, polls) = (tree.join("sub"), Cell::new(0_usize));
        let failed = Cell::new(None);
        let text = found(&tree, &|| {
            if polls.replace(polls.get().saturating_add(1)) == at
                // Windows may refuse to rename a folder in use.
                && std::fs::rename(&sub, tree.join("aside")).is_ok()
            {
                swapped.set(swapped.get().saturating_add(1));
                failed.set(link_dir(&outside, &sub).err());
            }
            false
        })?;
        assert!(failed.take().is_none(), "step {at}: no link was made");
        assert!(!text.contains("secret"), "step {at}: {text}");
    }
    let swapped = swapped.get();
    assert!(swapped > 2, "the swap was made {swapped} times");
    Ok(())
}

/// A file another program holds shut is counted as not read and hides no other match, and a file
/// past 260 characters is searched like any other.
#[test]
fn sim_a_search_counts_a_file_in_use_and_reads_a_long_path() -> TestResult {
    let (_base, tree, _outside) = guarded("search-in-use")?;
    let deep = vec!["d".repeat(60); 6].join("/");
    put(&tree, &format!("{deep}/far.txt"), "needle far\n")?;
    let text = while_shut(&tree.join("top.txt"), || found(&tree, &|| false))??;
    assert!(text.contains("sub/a.txt:1: needle inside"), "{text}");
    assert!(text.contains("far.txt:1: needle far"), "{text}");
    assert!(!text.contains("top.txt"), "{text}");
    assert!(text.contains("1 files unreadable"), "{text}");
    Ok(())
}

/// Windows opens one entry by its name in any case and by its 8.3 name: a start through the link
/// is refused by each, and one into `.git` by each spelling of it.
#[cfg(windows)]
#[test]
fn sim_no_spelling_starts_a_search_outside() -> TestResult {
    use crate::executor::sim_tree::has_short_name;

    let (_base, tree, outside) = guarded("search-spelling")?;
    link_dir(&outside, tree.join("a-long-link-name"))?;
    put(&tree, ".git/config", "needle in git\n")?;
    for start in [
        "A-LONG-LINK-NAME",
        ".GIT",
        "GIT~1",
        ".git.",
        ".git::$INDEX_ALLOCATION",
        r"sub\..\.git",
    ] {
        let refused = walk(&tree, start, &|| false);
        assert!(
            matches!(refused, Err(Unwalkable::Outside(_))),
            "{start}: {refused:?}"
        );
    }
    let there = has_short_name(&tree, "A-LONG~1", "a search")?;
    let short = walk(&tree, "A-LONG~1", &|| false);
    assert!(
        if there {
            matches!(short, Err(Unwalkable::Outside(_)))
        } else {
            matches!(short, Err(Unwalkable::Missing(_)))
        },
        "{short:?}"
    );
    // Paths that are no name.
    for start in ["sub:x", "C:", r"..\outside", r"sub\..\..\outside"] {
        let refused = walk(&tree, start, &|| false);
        assert!(refused.is_err(), "{start}: {refused:?}");
    }
    let text = found(&tree, &|| false)?;
    assert!(
        !text.contains("secret") && !text.contains("in git"),
        "{text}"
    );
    Ok(())
}
