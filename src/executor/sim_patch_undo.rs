//! Seeded simulations of a patch's rollback (larry#695, part 1 of larry#640): a
//! failed write gives the folder back from the undo record, by digest. Source: a
//! write-ahead undo log (SQLite's rollback journal, sqlite.org/atomiccommit.html),
//! CWE-59 (a link followed out of the tree) and CWE-367 (another writer between a
//! check and a write).

use std::io;
use std::path::Path;

use lgwks_std::seeded::Seeded;

use crate::executor::edit::EditError;
use crate::executor::sim_tree::{files_beneath, scratch, tree_digest};
use crate::sim_error::SimError;

use super::{FileReceipt, WRITTEN, apply_patch_with, five};

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The names `outcome` says stayed; none when it is not a partial patch, so an
/// assertion on them then fails.
fn stayed(outcome: &Result<Vec<FileReceipt>, EditError>) -> Vec<String> {
    match *outcome {
        Err(EditError::PartlyApplied { ref left, .. }) => left.clone(),
        Ok(_) | Err(_) => Vec::new(),
    }
}

/// Another writer changes a file the patch already wrote, then the patch fails:
/// the rollback keeps that writer's text and names the file, and gives the rest
/// back. Each seed picks the failing write and one written before it.
#[test]
fn sim_a_file_written_since_is_kept_and_named_by_the_rollback() -> TestResult {
    for seed in 0..64_u64 {
        let mut rng = Seeded::from_seed(seed);
        let failing = rng
            .index(WRITTEN.len().saturating_sub(1))?
            .saturating_add(1);
        let theirs = *WRITTEN
            .get(rng.index(failing)?)
            .ok_or(SimError::Missing("a written file"))?;
        let (root, sent) = five("sim-undo-since")?;
        let target = root.join(theirs);
        let outcome = apply_patch_with(&root, &sent, &mut |at| {
            if at == failing {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, "theirs\n")?;
                return Err(io::Error::other("injected"));
            }
            Ok(())
        });
        assert_eq!(stayed(&outcome), [theirs], "seed {seed}: {outcome:?}");
        assert_eq!(
            std::fs::read_to_string(&target)?,
            "theirs\n",
            "seed {seed}: the other writer's text is lost"
        );
    }
    Ok(())
}

/// A write that fails after its temporary was made leaves no temporary behind: a
/// file appears at a path the patch creates, so the link to it is refused.
#[test]
fn sim_a_failed_creation_leaves_no_temporary() -> TestResult {
    for (write, path) in [(1, "new/deep/c.txt"), (3, "other/e.txt")] {
        let (root, sent) = five("sim-undo-temporary")?;
        let target = root.join(path);
        let outcome = apply_patch_with(&root, &sent, &mut |at| {
            if at == write {
                let parent = target.parent().ok_or(io::ErrorKind::NotFound)?;
                std::fs::create_dir_all(parent)?;
                std::fs::write(&target, "theirs\n")?;
            }
            Ok(())
        });
        assert!(
            matches!(outcome, Err(EditError::Io { .. })),
            "{path}: {outcome:?}"
        );
        let mut found = files_beneath(&root)?;
        found.sort();
        let mut expected = vec!["a.txt", "b.txt", "d.txt", path];
        expected.sort_unstable();
        assert_eq!(found, expected, "{path}");
    }
    Ok(())
}

/// A patch that fails at any write gives every file back under the mode it had:
/// one rewritten, one removed and one moved alike.
#[cfg(unix)]
#[test]
fn sim_a_rollback_gives_each_file_back_its_mode() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let modes = [("a.txt", 0o700), ("b.txt", 0o640), ("d.txt", 0o755)];
    for failing in 0..WRITTEN.len() {
        let (root, sent) = five("sim-undo-modes")?;
        for (path, mode) in modes {
            std::fs::set_permissions(root.join(path), std::fs::Permissions::from_mode(mode))?;
        }
        let before = tree_digest(&root, false)?;
        let outcome = apply_patch_with(&root, &sent, &mut |at| {
            if at == failing {
                return Err(io::Error::other("injected"));
            }
            Ok(())
        });
        assert!(outcome.is_err(), "write {failing}: {outcome:?}");
        assert_eq!(tree_digest(&root, false)?, before, "write {failing}");
        for (path, mode) in modes {
            let found = std::fs::metadata(root.join(path))?.permissions().mode();
            assert_eq!(found & 0o777, mode, "write {failing}: {path}");
        }
    }
    Ok(())
}

/// A written file another process holds at the rollback is not touched: it is
/// named, and the rest is given back.
#[test]
fn sim_a_file_held_at_the_rollback_is_named_and_kept() -> TestResult {
    let (root, sent) = five("sim-undo-held")?;
    let first = root.join("a.txt");
    let mut other = None;
    let outcome = apply_patch_with(&root, &sent, &mut |at| {
        if at == 2 {
            // The same text in a new file, which this other writer holds.
            let swapped = root.join("a.swap");
            std::fs::write(&swapped, "ALPHA\n")?;
            std::fs::rename(&swapped, &first)?;
            let file = std::fs::File::open(&first)?;
            file.lock()?;
            other = Some(file);
            return Err(io::Error::other("injected"));
        }
        Ok(())
    });
    assert_eq!(stayed(&outcome), ["a.txt"], "{outcome:?}");
    assert_eq!(std::fs::read_to_string(&first)?, "ALPHA\n");
    assert!(!root.join("new").exists(), "the made folders go");
    drop(other);
    Ok(())
}

/// A folder that is gone by the time the patch fails has nothing to give back,
/// and nothing is made again.
#[test]
fn sim_a_rollback_of_a_folder_that_is_gone_names_nothing() -> TestResult {
    let (root, sent) = five("sim-undo-gone")?;
    let folder: &Path = &root;
    let outcome = apply_patch_with(folder, &sent, &mut |at| {
        if at == 2 {
            std::fs::remove_dir_all(folder)?;
            return Err(io::Error::other("injected"));
        }
        Ok(())
    });
    assert!(
        matches!(outcome, Err(EditError::Io { ref path, .. }) if path == "b.txt"),
        "{outcome:?}"
    );
    assert!(!folder.exists(), "nothing is made again");
    Ok(())
}

/// A folder the patch made, swapped for a link mid-patch, receives nothing from
/// the rollback, and the file under it is named.
#[cfg(unix)]
#[test]
fn sim_a_link_swapped_in_mid_patch_receives_nothing_from_the_rollback() -> TestResult {
    let (root, sent) = five("sim-undo-link")?;
    let outside = scratch("sim-undo-outside")?;
    std::fs::create_dir_all(outside.join("deep"))?;
    std::fs::write(outside.join("deep/c.txt"), "gamma\n")?;
    let untouched = tree_digest(&outside, false)?;
    let made = root.join("new");
    let outcome = apply_patch_with(&root, &sent, &mut |at| {
        if at == 2 {
            std::fs::remove_dir_all(&made)?;
            std::os::unix::fs::symlink(&*outside, &made)?;
            return Err(io::Error::other("injected"));
        }
        Ok(())
    });
    assert_eq!(stayed(&outcome), ["new/deep/c.txt"], "{outcome:?}");
    assert_eq!(tree_digest(&outside, false)?, untouched);
    assert_eq!(std::fs::read_to_string(root.join("a.txt"))?, "alpha\n");
    Ok(())
}
