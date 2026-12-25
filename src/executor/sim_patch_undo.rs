//! Seeded simulations of the undo of a session's patch (larry#640, larry#695):
//! a failed write gives the folder back from the undo record, by digest, and so
//! does the next start for a patch a kill cut off. For a kill the disk is copied
//! at each window of a patch: the copy is what a `kill -9` there leaves. Source:
//! a write-ahead undo log (SQLite's rollback journal,
//! sqlite.org/atomiccommit.html), CWE-59 (a link followed out of the tree) and
//! CWE-367 (another writer between a check and a write).

use std::io;
use std::path::{Path, PathBuf};

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::seeded::Seeded;

use crate::executor::Ledger;
use crate::executor::edit::{EditError, digest_of};
use crate::executor::patch::undo::{Before, PatchRecord, PatchedFile, recover};
use crate::executor::patch::{Patch, Undo, apply_patch_with as logged_with};
use crate::executor::recovery::{JOURNALS_DIR, RunLock};
use crate::executor::sim_tree::{Scratch, files_beneath, scratch, tree_digest};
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

/// The run every patch of the kill simulations belongs to.
const RUN: &str = "sim-run";

/// Every file and folder of `from`, copied into the folder `to`.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in std::fs::read_dir(from.join(&relative))? {
            let path = relative.join(entry?.file_name());
            if std::fs::symlink_metadata(from.join(&path))?.is_dir() {
                std::fs::create_dir_all(to.join(&path))?;
                pending.push(path);
            } else {
                std::fs::copy(from.join(&path), to.join(&path))?;
            }
        }
    }
    Ok(())
}

/// What a kill at one window of a patch leaves on disk.
struct Cut {
    /// The folder the patch ran in, put back to what the kill left.
    root: Scratch,
    /// The state directory as the kill left it.
    state: Scratch,
    /// The tree before the patch.
    before: String,
    /// The tree after the whole patch.
    after: String,
}

/// Runs the five writes and keeps the disk as it is before write `stop`, which
/// at five is after the last write and before the record is cleared.
fn cut_at(stop: usize) -> Result<Cut, SimError> {
    let (root, sent) = five("sim-undo-tree")?;
    let live = scratch("sim-undo-live")?;
    let ledger = Ledger::open(&live)?;
    let state = scratch("sim-undo-state")?;
    let kept = scratch("sim-undo-kept")?;
    let before = tree_digest(&root, false)?;
    let log = Undo {
        ledger: &ledger,
        task_id: RUN,
    };
    logged_with(&root, &sent, &log, &mut |at| {
        if at == stop {
            copy_tree(&root, &kept)?;
            for name in ["executor.db", "executor.db-wal"] {
                match std::fs::read(live.join(name))
                    .and_then(|held| crate::private::put(&state.join(name), &held))
                {
                    Err(cause) if cause.kind() != io::ErrorKind::NotFound => return Err(cause),
                    _ => {}
                }
            }
        }
        Ok(())
    })
    .map_err(io::Error::other)?;
    let after = tree_digest(&root, false)?;
    assert!(
        ledger.patch_records()?.is_empty(),
        "a whole patch left its record"
    );
    std::fs::remove_dir_all(&*root)?;
    copy_tree(&kept, &root)?;
    Ok(Cut {
        root,
        state,
        before,
        after,
    })
}

/// The id of the one record `ledger` holds.
fn record(ledger: &Ledger) -> Result<String, SimError> {
    match *ledger.patch_records()?.as_slice() {
        [(ref id, ref task)] if task == RUN => Ok(id.clone()),
        _ => Err(SimError::Missing("one record of this run")),
    }
}

/// A patch stopped after any number of its writes is undone whole by the next
/// start, and a second recovery finds nothing.
#[test]
fn sim_a_patch_stopped_after_any_write_recovers_to_one_side() -> TestResult {
    for stop in 0..=WRITTEN.len() {
        let cut = cut_at(stop)?;
        assert_ne!(cut.before, cut.after);
        let ledger = Ledger::open(&cut.state)?;
        let undone = recover(&ledger, &cut.state)?;
        assert_eq!((undone.patches, undone.left.len()), (1, 0), "stop {stop}");
        assert_eq!(tree_digest(&cut.root, false)?, cut.before, "stop {stop}");
        assert!(ledger.patch_records()?.is_empty(), "stop {stop}");
        let again = recover(&ledger, &cut.state)?;
        assert_eq!((again.patches, again.left.len()), (0, 0), "stop {stop}");
        assert_eq!(tree_digest(&cut.root, false)?, cut.before, "stop {stop}");
    }
    Ok(())
}

/// A kill inside a write leaves the temporary file, half written or whole, or a
/// created file still beside it: recovery removes each, for every write.
#[test]
fn sim_a_kill_inside_a_write_leaves_no_temporary() -> TestResult {
    let creations = [("new/deep/c.txt", "gamma\n"), ("other/e.txt", "DELTA\n")];
    for seed in 0..64_u64 {
        let mut rng = Seeded::from_seed(seed);
        let stop = rng.index(WRITTEN.len())?;
        let path = *WRITTEN.get(stop).ok_or(SimError::Missing("a write"))?;
        let cut = cut_at(stop)?;
        let ledger = Ledger::open(&cut.state)?;
        let target = cut.root.join(path);
        let parent = target.parent().ok_or(SimError::Missing("a parent"))?;
        std::fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(".larry-patch-{}.{stop}.tmp", record(&ledger)?));
        let whole = creations.iter().find(|&&(made, _)| made == path);
        let bytes = match whole {
            Some(&(_, text)) => text,
            None => "DEL",
        };
        std::fs::write(&temporary, bytes)?;
        // A creation is linked to its name before its temporary goes.
        if whole.is_some() && rng.below(2)? == 0 {
            std::fs::hard_link(&temporary, &target)?;
        }
        let undone = recover(&ledger, &cut.state)?;
        assert_eq!(undone.left, Vec::<String>::new(), "seed {seed}");
        assert_eq!(tree_digest(&cut.root, false)?, cut.before, "seed {seed}");
    }
    Ok(())
}

/// A file someone changed after the kill is not overwritten: recovery names it,
/// undoes the rest and clears the record.
#[test]
fn sim_a_file_changed_after_the_kill_is_kept_and_named() -> TestResult {
    let cut = cut_at(3)?;
    std::fs::write(cut.root.join("a.txt"), "theirs\n")?;
    let ledger = Ledger::open(&cut.state)?;
    let undone = recover(&ledger, &cut.state)?;
    assert_eq!(undone.left, ["a.txt"]);
    assert_eq!(std::fs::read_to_string(cut.root.join("a.txt"))?, "theirs\n");
    assert_eq!(std::fs::read_to_string(cut.root.join("b.txt"))?, "beta\n");
    assert!(!cut.root.join("new").exists(), "the made folders go");
    assert!(ledger.patch_records()?.is_empty());
    Ok(())
}

/// Two dead runs that patched one file, the second over what the first left, are
/// undone newest first, so the file is the one from before either.
#[test]
fn sim_two_cut_patches_of_one_file_are_undone_newest_first() -> TestResult {
    for seed in 0..32_u64 {
        let mut rng = Seeded::from_seed(seed);
        let versions: Vec<String> = (0..3)
            .map(|at| format!("version {at} {}\n", rng.next_u64()))
            .collect();
        let [ref first, ref second, ref third] = *versions.as_slice() else {
            return Err(SimError::Missing("three versions").into());
        };
        let root = scratch("sim-undo-stacked")?;
        let state = scratch("sim-undo-stacked-state")?;
        let ledger = Ledger::open(&state)?;
        for (id, before, after) in [("a-older", first, second), ("b-newer", second, third)] {
            let patched = PatchedFile {
                path: "one.txt".to_owned(),
                before: Some(Before {
                    text: before.clone(),
                    mode: 0o600,
                }),
                after: Some(digest_of(after)),
            };
            let held = PatchRecord {
                id: id.to_owned(),
                root: std::path::absolute(&*root)?,
                files: vec![patched],
                folders: Vec::new(),
            };
            ledger.patch_begin(id, &held)?;
        }
        std::fs::write(root.join("one.txt"), third)?;
        let undone = recover(&ledger, &state)?;
        assert_eq!(undone.left, Vec::<String>::new(), "seed {seed}");
        assert_eq!(undone.patches, 2, "seed {seed}");
        let found = std::fs::read_to_string(root.join("one.txt"))?;
        assert_eq!(&found, first, "seed {seed}");
    }
    Ok(())
}

/// A folder swapped for a link after the kill receives nothing from recovery.
#[cfg(unix)]
#[test]
fn sim_a_link_swapped_in_after_the_kill_receives_nothing() -> TestResult {
    let cut = cut_at(2)?;
    let outside = scratch("sim-undo-outside")?;
    std::fs::create_dir_all(outside.join("deep"))?;
    std::fs::write(outside.join("deep/c.txt"), "gamma\n")?;
    let untouched = tree_digest(&outside, false)?;
    std::fs::remove_dir_all(cut.root.join("new"))?;
    std::os::unix::fs::symlink(&*outside, cut.root.join("new"))?;
    let ledger = Ledger::open(&cut.state)?;
    let undone = recover(&ledger, &cut.state)?;
    assert!(
        undone.left.iter().any(|left| left == "new/deep/c.txt"),
        "{:?}",
        undone.left
    );
    assert_eq!(tree_digest(&outside, false)?, untouched);
    assert_eq!(std::fs::read_to_string(cut.root.join("a.txt"))?, "alpha\n");
    Ok(())
}

/// A run that still holds its lock keeps its patch; once it is gone the next
/// start undoes it.
#[test]
fn sim_a_live_run_keeps_its_patch() -> TestResult {
    let cut = cut_at(3)?;
    std::fs::create_dir_all(cut.state.join(JOURNALS_DIR))?;
    let held = RunLock::take(&cut.state, RUN)?.ok_or(SimError::Missing("the run lock"))?;
    let ledger = Ledger::open(&cut.state)?;
    let left_alone = tree_digest(&cut.root, false)?;
    assert_eq!(recover(&ledger, &cut.state)?.patches, 0);
    assert_eq!(tree_digest(&cut.root, false)?, left_alone);
    held.release()?;
    assert_eq!(recover(&ledger, &cut.state)?.patches, 1);
    assert_eq!(tree_digest(&cut.root, false)?, cut.before);
    Ok(())
}

/// A patch whose folder is gone, as a swept session copy is, drops its record.
#[test]
fn sim_a_patch_of_a_folder_that_is_gone_drops_its_record() -> TestResult {
    let cut = cut_at(3)?;
    std::fs::remove_dir_all(&*cut.root)?;
    let ledger = Ledger::open(&cut.state)?;
    let undone = recover(&ledger, &cut.state)?;
    assert_eq!((undone.patches, undone.left.len()), (1, 0));
    assert!(ledger.patch_records()?.is_empty());
    assert!(!cut.root.exists(), "nothing is made again");
    Ok(())
}

/// A file another process holds at recovery stays, and so does the record: the
/// next start finishes the undo.
#[test]
fn sim_a_held_file_keeps_the_record_for_the_next_start() -> TestResult {
    let cut = cut_at(3)?;
    let other = std::fs::File::open(cut.root.join("a.txt"))?;
    other.lock()?;
    let ledger = Ledger::open(&cut.state)?;
    let first = recover(&ledger, &cut.state)?;
    assert_eq!((first.patches, first.left), (0, vec!["a.txt".to_owned()]));
    assert_eq!(ledger.patch_records()?.len(), 1);
    drop(other);
    let second = recover(&ledger, &cut.state)?;
    assert_eq!((second.patches, second.left.len()), (1, 0));
    assert_eq!(tree_digest(&cut.root, false)?, cut.before);
    Ok(())
}

/// The five writes under `ledger`, with the step after the last one failing.
fn fails_after_the_last_write(
    root: &Path,
    sent: &Patch,
    ledger: &Ledger,
) -> Result<Vec<FileReceipt>, EditError> {
    let log = Undo {
        ledger,
        task_id: RUN,
    };
    logged_with(root, sent, &log, &mut |at| {
        if at == WRITTEN.len() {
            return Err(io::Error::other("injected"));
        }
        Ok(())
    })
}

/// A patch whose step after the last write fails is given back whole, and every
/// file has the mode it had: an updated, a removed and a moved one alike.
#[cfg(unix)]
#[test]
fn sim_a_patch_failing_after_its_last_write_is_given_back() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let (root, sent) = five("sim-undo-last")?;
    let modes = [("a.txt", 0o700), ("b.txt", 0o640), ("d.txt", 0o755)];
    for (path, mode) in modes {
        std::fs::set_permissions(root.join(path), std::fs::Permissions::from_mode(mode))?;
    }
    let before = tree_digest(&root, false)?;
    let state = scratch("sim-undo-last-state")?;
    let ledger = Ledger::open(&state)?;
    let outcome = fails_after_the_last_write(&root, &sent, &ledger);
    assert!(
        matches!(outcome, Err(EditError::Io { ref path, .. }) if path == "d.txt"),
        "{outcome:?}"
    );
    assert_eq!(tree_digest(&root, false)?, before);
    assert!(ledger.patch_records()?.is_empty());
    for (path, mode) in modes {
        let found = std::fs::metadata(root.join(path))?.permissions().mode();
        assert_eq!(found & 0o777, mode, "{path}");
    }
    Ok(())
}

/// A ledger that cannot keep the record lets nothing be written; one that cannot
/// clear it gives the patch back, and the next start drops the record.
#[test]
fn sim_a_ledger_that_refuses_leaves_the_tree_as_it_was() -> TestResult {
    for (event, held) in [("INSERT", 0), ("DELETE", 1)] {
        let (root, sent) = five("sim-undo-refused")?;
        let before = tree_digest(&root, false)?;
        let state = scratch("sim-undo-refused-state")?;
        let ledger = Ledger::open(&state)?;
        let store = Connection::open(state.join("executor.db"))?;
        store.execute_batch(&format!(
            "CREATE TRIGGER refuse BEFORE {event} ON patch_writes \
             BEGIN SELECT RAISE(ABORT, 'refused'); END"
        ))?;
        let log = Undo {
            ledger: &ledger,
            task_id: RUN,
        };
        let mut windows = 0_usize;
        let outcome = logged_with(&root, &sent, &log, &mut |_| {
            windows = windows.saturating_add(1);
            Ok(())
        });
        assert!(
            matches!(outcome, Err(EditError::UndoLog { .. })),
            "{event}: {outcome:?}"
        );
        assert_eq!(
            windows == 0,
            event == "INSERT",
            "{event}: {windows} windows"
        );
        assert_eq!(tree_digest(&root, false)?, before, "{event}");
        assert_eq!(ledger.patch_records()?.len(), held, "{event}");
        store.execute_batch("DROP TRIGGER refuse")?;
        assert_eq!(recover(&ledger, &state)?.patches, held, "{event}");
        assert_eq!(tree_digest(&root, false)?, before, "{event}");
    }
    Ok(())
}

/// Eight starts at once undo one cut patch exactly once.
#[test]
fn sim_starts_at_once_undo_a_cut_patch_once() -> TestResult {
    for seed in 0..8 {
        let cut = cut_at(4)?;
        let state: &Path = &cut.state;
        let counts = std::thread::scope(|owner| {
            // Every start is spawned before any is joined.
            let mut starts = Vec::new();
            for _ in 0..8 {
                starts.push(owner.spawn(move || {
                    let ledger = Ledger::open(state)?;
                    recover(&ledger, state)
                }));
            }
            starts
                .into_iter()
                .map(std::thread::ScopedJoinHandle::join)
                .collect::<Vec<_>>()
        });
        let mut patches = 0_usize;
        for count in counts {
            let undone = count.map_err(|panic| format!("seed {seed}: {panic:?}"))??;
            assert_eq!(undone.left.len(), 0, "seed {seed}");
            patches = patches.saturating_add(undone.patches);
        }
        assert_eq!(patches, 1, "seed {seed}");
        assert_eq!(tree_digest(&cut.root, false)?, cut.before, "seed {seed}");
    }
    Ok(())
}
