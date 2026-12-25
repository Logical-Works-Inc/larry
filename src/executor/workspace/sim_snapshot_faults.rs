//! Seeded adversarial fault injection through the snapshot, its copy, its apply and its summary
//! (larry#575): a listing past its byte bound, a damaged index, hostile names and entries, the
//! walk's own bounds, every apply fault and a diff too long to name. Each answer is asserted as
//! its exact typed error or exact lines, and one seed drives every draw.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use lgwks_std::seeded::Seeded;

use super::super::{
    ApplyFault, Copied, Limits, MAX_BYTES, MAX_DEPTH, MAX_FILES, MAX_LISTING_BYTES, copy_bounded,
    copy_entries, copy_file, summary, walk,
};
use crate::executor::AuthorFault;
use crate::executor::ExecError;
use crate::executor::dotgit::names::{FAMILIES, disguise};
use crate::executor::sim_tree::{Scratch, files_beneath, path_env, scratch};
use crate::executor::workspace::{Diff, DiffSink, Workspace};
use crate::sim_error::SimError;

/// What every simulation here returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The seeds the fault models replay.
const SEEDS: [u64; 3] = [
    0x5EED_0000_0000_0041,
    0x5EED_0000_0000_0042,
    0xDEAD_BEEF_CAFE_0041,
];

/// A folder to copy and a state directory, both removed when their guards drop.
fn rooms() -> Result<(Scratch, Scratch), SimError> {
    Ok((scratch("snap-fault-origin")?, scratch("snap-fault-state")?))
}

/// Runs git with `arguments` inside `directory` under only the test's PATH.
fn git(directory: &Path, state: &Path, arguments: &[&str]) -> TestResult {
    let status = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .env_clear()
        .env("PATH", path_env()?)
        .env("HOME", state)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {arguments:?} failed: {status}").into())
    }
}

/// The bounds of a run with `files` entries and every other bound standard.
const fn files_bound(files: usize) -> Limits {
    Limits {
        files,
        bytes: MAX_BYTES,
        depth: MAX_DEPTH,
    }
}

/// Names the git listing cannot hold are refused by that bound, the listing child is ended, and
/// no workspace is left (CWE-770, larry#243). The names are long and nested so the bound is
/// passed with far fewer files than the file bound allows.
#[test]
fn sim_a_listing_past_its_byte_bound_is_refused_and_leaves_nothing() -> TestResult {
    let (root, state) = rooms()?;
    git(&root, &state, &["init", "--quiet"])?;
    let mut deep = root.to_path_buf();
    for _ in 0..3 {
        deep.push("d".repeat(200));
    }
    std::fs::create_dir_all(&deep)?;
    let entry_bytes: u64 = 3 * 201 + 180 + 1;
    let wanted = MAX_LISTING_BYTES
        .checked_div(entry_bytes)
        .ok_or("an entry has bytes")?
        + 2;
    for index in 0..wanted {
        std::fs::File::create(deep.join(format!("{index:0>180}")))?;
    }
    match Workspace::snapshot(&state, &root, "long", &path_env()?) {
        Err(ExecError::SnapshotTooLarge { what, limit }) => {
            assert_eq!((what, limit), ("bytes of file names", MAX_LISTING_BYTES));
        }
        other => return Err(format!("not the listing bound: {:?}", other.err()).into()),
    }
    assert!(!state.join("ws").join("long").exists(), "a copy was left");
    Ok(())
}

/// A repository whose index git cannot read is refused at the listing, never walked, since a
/// walk would copy what its ignore rules hide (CWE-754, larry#243).
#[test]
fn sim_a_damaged_index_is_a_failed_listing_never_a_walk() -> TestResult {
    for seed in SEEDS {
        let (root, state) = rooms()?;
        git(&root, &state, &["init", "--quiet"])?;
        let mut rng = Seeded::from_seed(seed);
        let junk = vec![u8::try_from(rng.below(256)?)?; 64];
        std::fs::write(root.join(".git").join("index"), junk)?;
        std::fs::write(root.join("a.txt"), "a\n")?;
        match Workspace::snapshot(&state, &root, "damaged", &path_env()?) {
            Err(ExecError::Git { step, detail }) => {
                assert_eq!(step, "ls-files", "seed {seed:#x}");
                assert_eq!(detail, "git could not list the folder", "seed {seed:#x}");
            }
            other => return Err(format!("seed {seed:#x}: {:?}", other.err()).into()),
        }
        assert!(!state.join("ws").join("damaged").exists(), "seed {seed:#x}");
    }
    Ok(())
}

/// A listed name that is not UTF-8 is refused as bad data, never lossily renamed into a copy
/// (CWE-176). Only Linux file systems hold such a name; elsewhere the arm does not exist.
#[test]
fn sim_a_listed_name_that_is_not_utf8_is_refused() -> TestResult {
    let (root, state) = rooms()?;
    git(&root, &state, &["init", "--quiet"])?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        std::fs::write(root.join(std::ffi::OsStr::from_bytes(b"f-\xff")), "x\n")?;
        match Workspace::snapshot(&state, &root, "odd", &path_env()?) {
            Err(ExecError::Workspace(cause)) => assert_eq!(cause.kind(), ErrorKind::InvalidData),
            other => return Err(format!("not the name refusal: {:?}", other.err()).into()),
        }
    }
    Ok(())
}

/// A bare repository is no work tree, so its folder is walked and copied as the files it holds
/// (git-rev-parse(1) `--is-inside-work-tree`, ADR 0046).
#[test]
fn sim_a_bare_repository_is_walked_as_a_folder() -> TestResult {
    let (root, state) = rooms()?;
    git(&root, &state, &["init", "--bare", "--quiet"])?;
    let (workspace, copied) = Workspace::snapshot(&state, &root, "bare", &path_env()?)?;
    let want = files_beneath(&root)?;
    assert_eq!(files_beneath(workspace.path())?, want);
    assert_eq!(copied.files, want.len());
    assert_eq!(
        std::fs::read(workspace.path().join("HEAD"))?,
        std::fs::read(root.join("HEAD"))?
    );
    Ok(())
}

/// A walked folder copies its files and links but no `.git` entry of any case and no fifo,
/// which a copy would block on forever (CWE-400, CWE-178, larry#343).
#[cfg(unix)]
#[test]
fn sim_a_walk_skips_every_git_entry_and_every_fifo() -> TestResult {
    let (root, _state) = rooms()?;
    std::fs::create_dir_all(root.join("sub").join(".Git"))?;
    std::fs::write(root.join("sub").join(".Git").join("config"), "x\n")?;
    std::fs::create_dir_all(root.join("other"))?;
    std::fs::write(root.join("other").join(".git"), "gitdir: nowhere\n")?;
    std::fs::write(root.join("sub").join("kept"), "kept\n")?;
    std::os::unix::fs::symlink("kept", root.join("sub").join("link"))?;
    let made = Command::new("mkfifo").arg(root.join("pipe")).status()?;
    assert!(made.success(), "the fifo is made");
    let found = walk(&root, Limits::STANDARD)?;
    assert_eq!(
        found,
        [PathBuf::from("sub/kept"), PathBuf::from("sub/link")]
    );
    Ok(())
}

/// A walk past the file bound is refused whether one directory holds too many names or the
/// files found and the directories still to visit add up past it (CWE-770, larry#243).
#[test]
fn sim_a_walk_past_the_file_bound_is_refused_in_one_folder_or_across_them() -> TestResult {
    let (root, _state) = rooms()?;
    for name in ["x", "y", "z"] {
        std::fs::write(root.join(name), name)?;
    }
    match walk(&root, files_bound(2)) {
        Err(ExecError::SnapshotTooLarge { what, limit }) => {
            assert_eq!((what, limit), ("files", 2));
        }
        other => return Err(format!("one folder: {other:?}").into()),
    }
    let (spread, _state) = rooms()?;
    for name in ["a", "b"] {
        std::fs::create_dir(spread.join(name))?;
    }
    for name in ["one", "two"] {
        std::fs::write(spread.join("b").join(name), name)?;
    }
    match walk(&spread, files_bound(2)) {
        Err(ExecError::SnapshotTooLarge { what, limit }) => {
            assert_eq!((what, limit), ("files", 2));
        }
        other => return Err(format!("across folders: {other:?}").into()),
    }
    Ok(())
}

/// A listed path that leaves the folder or names a `.git` is refused before anything is read,
/// so a hostile listing never reaches outside (CWE-22, CWE-59, ADR 0046).
#[test]
fn sim_a_listed_path_that_leaves_the_folder_is_refused() -> TestResult {
    let (root, into) = rooms()?;
    for hostile in [
        "../outside",
        "/etc/passwd",
        ".git/config",
        "a/./../../b",
        "x/.GIT/y",
    ] {
        let listed = [PathBuf::from(hostile)];
        match copy_entries(&root, &into, &listed, Limits::STANDARD) {
            Err(ExecError::Workspace(cause)) => {
                assert_eq!(cause.kind(), ErrorKind::InvalidInput, "{hostile}");
                assert_eq!(
                    cause.to_string(),
                    format!("a listed path leaves the folder: {hostile}")
                );
            }
            other => return Err(format!("{hostile}: {other:?}").into()),
        }
    }
    assert!(files_beneath(&into)?.is_empty(), "nothing was written");
    Ok(())
}

/// A listing that named a path another spelling of `.git` opens is refused as one that names
/// `.git` is, so nothing but the listing's own rule stands between it and a copy (larry#1071).
#[test]
fn sim_a_listed_path_through_a_disguised_name_is_refused() -> TestResult {
    let (root, into) = rooms()?;
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        for family in 0..FAMILIES {
            let hostile = PathBuf::from(format!("sub/{}/x", disguise(&mut rng, family)?));
            std::fs::create_dir_all(root.join(&hostile))?;
            match copy_entries(&root, &into, &[hostile], Limits::STANDARD) {
                Err(ExecError::Workspace(cause)) => {
                    assert_eq!(cause.kind(), ErrorKind::InvalidInput, "{seed:#x} {family}");
                }
                other => return Err(format!("{seed:#x} {family}: {other:?}").into()),
            }
        }
    }
    assert!(files_beneath(&into)?.is_empty(), "nothing was written");
    Ok(())
}

/// A listed directory (git lists a submodule as one) and a listed missing file are skipped, and
/// the file bound counts only what is copied (CWE-770, larry#243).
#[test]
fn sim_a_listed_directory_is_skipped_and_the_file_bound_counts_copies() -> TestResult {
    let (root, into) = rooms()?;
    std::fs::create_dir(root.join("module"))?;
    std::fs::write(root.join("one"), "1")?;
    std::fs::write(root.join("two"), "22")?;
    let listed = ["module", "gone", "one"].map(PathBuf::from);
    let copied = copy_entries(&root, &into, &listed, files_bound(1))?;
    assert_eq!(copied, Copied { files: 1, bytes: 1 });
    assert_eq!(files_beneath(&into)?, ["one"]);
    let (second, into) = rooms()?;
    std::fs::write(second.join("one"), "1")?;
    std::fs::write(second.join("two"), "22")?;
    match copy_entries(
        &second,
        &into,
        &["one", "two"].map(PathBuf::from),
        files_bound(1),
    ) {
        Err(ExecError::SnapshotTooLarge { what, limit }) => {
            assert_eq!((what, limit), ("files", 1));
        }
        other => return Err(format!("past the bound: {other:?}").into()),
    }
    Ok(())
}

/// A PATH with no git, or a workspace whose tree a file already holds, is a typed refusal and
/// leaves no copy (CWE-426, CWE-754, larry#243).
#[test]
fn sim_a_snapshot_whose_git_cannot_start_or_init_is_typed() -> TestResult {
    let (root, state) = rooms()?;
    std::fs::write(root.join("a"), "a")?;
    let absent = state.join("no-bin").display().to_string();
    match Workspace::snapshot(&state, &root, "nogit", &absent) {
        Err(ExecError::Spawn { argv0, source }) => {
            assert_eq!(
                (argv0.as_str(), source.kind()),
                ("git", ErrorKind::NotFound)
            );
        }
        other => return Err(format!("no git: {:?}", other.err()).into()),
    }
    let held = state.join("ws").join("held");
    std::fs::create_dir_all(&held)?;
    std::fs::write(held.join("tree"), "a file")?;
    match Workspace::snapshot(&state, &root, "held", &path_env()?) {
        Err(ExecError::Git { step, .. }) => assert_eq!(step, "init"),
        other => return Err(format!("a held tree: {:?}", other.err()).into()),
    }
    assert!(!held.exists(), "the refused copy was removed");
    Ok(())
}

/// The change a session made goes back only whole and unaltered: a cut diff, a changed digest,
/// an unwritable patch, a missing folder and a patch git refuses are each their own fault, and
/// the folder is unchanged by every one of them (CWE-345, larry#243).
#[test]
fn sim_every_apply_fault_is_typed_and_leaves_the_folder_unchanged() -> TestResult {
    for seed in SEEDS {
        let (root, state) = rooms()?;
        std::fs::write(root.join("a.txt"), format!("{seed:x}\n"))?;
        let (workspace, _) = Workspace::snapshot(&state, &root, "apply", &path_env()?)?;
        let base = workspace.head()?;
        std::fs::write(workspace.path().join("a.txt"), "changed\n")?;
        let mut diff = workspace.diff(&base)?.ok_or("the work tree is gone")?;
        let sealed = diff.digest.clone();

        // A cut diff whose whole change is no longer kept beside it (ADR 0251).
        let whole = workspace.root.join(super::super::CHANGE_FILE);
        let kept = std::fs::read(&whole)?;
        std::fs::remove_file(&whole)?;
        diff.truncated = true;
        assert!(matches!(
            workspace.apply(&root, &diff),
            Err(ApplyFault::Truncated)
        ));
        std::fs::write(&whole, kept)?;
        diff.truncated = false;
        diff.digest = "0".repeat(64);
        assert!(matches!(
            workspace.apply(&root, &diff),
            Err(ApplyFault::DigestMismatch)
        ));
        diff.digest = sealed;

        match workspace.apply(&state.join("absent"), &diff) {
            Err(ApplyFault::Io(cause)) => assert_eq!(cause.kind(), ErrorKind::NotFound),
            other => return Err(format!("seed {seed:#x}: missing folder: {other:?}").into()),
        }
        let patch = workspace.root.join("apply.patch");
        std::fs::remove_file(&patch)?;
        std::fs::create_dir(&patch)?;
        match workspace.apply(&root, &diff) {
            Err(ApplyFault::Io(cause)) => assert_eq!(cause.kind(), ErrorKind::IsADirectory),
            other => return Err(format!("seed {seed:#x}: held patch: {other:?}").into()),
        }
        std::fs::remove_dir(&patch)?;
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt"))?,
            format!("{seed:x}\n"),
            "seed {seed:#x}: refused applies wrote nothing"
        );

        workspace.apply(&root, &diff)?;
        match workspace.apply(&root, &diff) {
            Err(ApplyFault::Git { detail }) => assert!(
                detail.contains("a.txt"),
                "seed {seed:#x}: git names the file: {detail:?}"
            ),
            other => return Err(format!("seed {seed:#x}: applied twice: {other:?}").into()),
        }
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt"))?,
            "changed\n",
            "seed {seed:#x}: the refused second apply changed nothing"
        );
    }
    Ok(())
}

/// A diff text as the review reads it.
fn diff_of(text: &str) -> Result<Diff, std::io::Error> {
    let mut sink = DiffSink::new();
    sink.push(text.as_bytes())?;
    Ok(sink.finish())
}

/// A diff over the named-file bound names the first twelve and counts the rest, counts removed
/// and added lines only inside hunks, and ignores what precedes the first header (larry#243).
#[test]
fn sim_a_long_summary_names_twelve_files_and_counts_the_rest() -> TestResult {
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let extra = usize::try_from(rng.below(5)?)?.saturating_add(1);
        let total = 12 + extra;
        let mut text = String::from("+stray line before any file\n-another\n");
        text.push_str("diff --git header-without-a-b-side\n");
        text.push_str("--- not a hunk line\n@@ -1 +0,0 @@\n-gone\n");
        text.extend((1..total).map(|index| {
            format!(
                "diff --git a/f{index} b/f{index}\nindex 0..1\n--- a/f{index}\n+++ b/f{index}\n@@ -1 +1 @@\n-old\n+new\n"
            )
        }));
        let lines = summary(&diff_of(&text)?);
        let added = total - 1;
        assert_eq!(
            lines.first().map(String::as_str),
            Some(format!("{total} files changed, +{added} -{total}").as_str()),
            "seed {seed:#x}"
        );
        assert_eq!(
            lines.get(1).map(String::as_str),
            Some("header-without-a-b-side  changed  +0 -1"),
            "seed {seed:#x}"
        );
        assert_eq!(
            lines.get(2).map(String::as_str),
            Some("f1  changed  +1 -1"),
            "seed {seed:#x}"
        );
        assert_eq!(lines.len(), 14, "seed {seed:#x}: totals, twelve, rest");
        assert_eq!(
            lines.last().cloned(),
            Some(format!("… and {extra} more")),
            "seed {seed:#x}"
        );
    }
    assert_eq!(summary(&diff_of("")?), ["0 files changed, +0 -0"]);
    Ok(())
}

/// The folders the byte bound sim draws.
const BOUND_SEEDS: u64 = 48;

/// larry#514: the byte bound is judged before a file is written, so the file that would pass it
/// is absent, never copied whole and then counted (CWE-400).
#[test]
fn sim_a_file_past_the_byte_bound_is_never_written() -> TestResult {
    let (mut served, mut refused) = (0_u64, 0_u64);
    for seed in 0..BOUND_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let (root, into) = rooms()?;
        let mut sizes = Vec::new();
        let mut listed = Vec::new();
        for index in 0..=rng.below(5)? {
            let size = rng.below(4096)?;
            let name = format!("f{index}");
            std::fs::write(root.join(&name), vec![b'x'; usize::try_from(size)?])?;
            sizes.push(size);
            listed.push(PathBuf::from(name));
        }
        let total: u64 = sizes.iter().sum();
        let bound = if rng.below(4)? == 0 {
            total
        } else {
            rng.below(total.max(1))?
        };
        // The reference: the files copied are the longest run from the first that fits.
        let mut held = 0_u64;
        let mut fit = Vec::new();
        for (name, &size) in listed.iter().zip(&sizes) {
            if held.saturating_add(size) > bound {
                break;
            }
            held = held.saturating_add(size);
            fit.push(name.display().to_string());
        }
        let limits = Limits {
            files: MAX_FILES,
            bytes: bound,
            depth: MAX_DEPTH,
        };
        match copy_entries(&root, &into, &listed, limits) {
            Ok(copied) => {
                let want = Copied {
                    files: listed.len(),
                    bytes: total,
                };
                assert_eq!(copied, want, "seed {seed}");
                assert!(total <= bound, "seed {seed}: served past the bound");
                served = served.saturating_add(1);
            }
            Err(ExecError::SnapshotTooLarge { what, limit }) => {
                assert_eq!((what, limit), ("bytes", bound), "seed {seed}");
                assert!(total > bound, "seed {seed}: refused within the bound");
                refused = refused.saturating_add(1);
            }
            Err(other) => return Err(format!("seed {seed}: {other}").into()),
        }
        assert_eq!(files_beneath(&into)?, fit, "seed {seed}: what was written");
    }
    assert!(
        served > 0 && refused > 0,
        "served {served}, refused {refused}"
    );
    Ok(())
}

/// larry#514: a sparse file of twice the standard bound is refused with no byte of it written
/// (CWE-400, CWE-409: small on disk, huge when read).
#[test]
fn a_sparse_file_past_the_byte_bound_is_refused_before_any_byte_is_written() -> TestResult {
    let (root, into) = rooms()?;
    std::fs::File::create(root.join("big"))?.set_len(MAX_BYTES.saturating_mul(2))?;
    match copy_entries(&root, &into, &[PathBuf::from("big")], Limits::STANDARD) {
        Err(ExecError::SnapshotTooLarge { what, limit }) => {
            assert_eq!((what, limit), ("bytes", MAX_BYTES));
        }
        other => return Err(format!("not the byte bound: {other:?}").into()),
    }
    assert!(files_beneath(&into)?.is_empty(), "bytes were written");
    Ok(())
}

/// A file `levels` directories deep beside a shallow one, in `root`.
fn nest(root: &Path, levels: usize) -> TestResult {
    let deep: PathBuf = std::iter::repeat_n("d", levels).collect();
    std::fs::create_dir_all(root.join(&deep))?;
    std::fs::write(root.join(deep).join("leaf"), "leaf\n")?;
    std::fs::write(root.join("top"), "top\n")?;
    Ok(())
}

/// larry#514: the depth bound holds for a git listing as it does for a walk, so one tree gets
/// one answer with git and without it: served at the bound, refused one level past it.
#[test]
fn sim_a_git_tracked_path_past_the_depth_bound_is_refused() -> TestResult {
    let mut bounds = vec![MAX_DEPTH];
    for seed in SEEDS {
        bounds.push(usize::try_from(Seeded::from_seed(seed).below(6)?)?.saturating_add(1));
    }
    for depth in bounds {
        let past = depth.saturating_add(1);
        for (levels, repository) in [(depth, true), (depth, false), (past, true), (past, false)] {
            let tag = format!("bound {depth}, {levels} levels, repository {repository}");
            let (root, state) = rooms()?;
            nest(&root, levels)?;
            if repository {
                git(&root, &state, &["init", "--quiet"])?;
                git(&root, &state, &["add", "-A"])?;
            }
            let limits = Limits {
                files: MAX_FILES,
                bytes: MAX_BYTES,
                depth,
            };
            match Workspace::snapshot_within(&state, &root, "deep", &path_env()?, limits) {
                Ok((workspace, copied)) => {
                    assert!(levels <= depth, "{tag}: served past the bound");
                    assert_eq!(copied.files, 2, "{tag}");
                    let leaf: PathBuf = std::iter::repeat_n("d", levels).collect();
                    assert!(workspace.path().join(leaf).join("leaf").is_file(), "{tag}");
                }
                Err(ExecError::SnapshotTooLarge { what, limit }) => {
                    assert!(levels > depth, "{tag}: refused within the bound");
                    assert_eq!(
                        (what, limit),
                        ("directory levels", u64::try_from(depth)?),
                        "{tag}"
                    );
                    assert!(!state.join("ws").join("deep").exists(), "{tag}");
                }
                Err(other) => return Err(format!("{tag}: {other}").into()),
            }
        }
    }
    Ok(())
}

/// larry#514: git still lists a tracked file the person deleted, and the depth bound counts
/// what is copied, so a deleted path below the bound never refuses the folder (ADR 0164).
#[test]
fn sim_a_deleted_tracked_file_past_the_depth_bound_is_not_counted() -> TestResult {
    for seed in SEEDS {
        let depth = usize::try_from(Seeded::from_seed(seed).below(6)?)?.saturating_add(1);
        let (root, state) = rooms()?;
        nest(&root, depth.saturating_add(1))?;
        git(&root, &state, &["init", "--quiet"])?;
        git(&root, &state, &["add", "-A"])?;
        std::fs::remove_dir_all(root.join("d"))?;
        let limits = Limits {
            files: MAX_FILES,
            bytes: MAX_BYTES,
            depth,
        };
        let (workspace, copied) =
            Workspace::snapshot_within(&state, &root, "gone", &path_env()?, limits)?;
        assert_eq!(copied, Copied { files: 1, bytes: 4 }, "seed {seed:#x}");
        assert_eq!(files_beneath(workspace.path())?, ["top"], "seed {seed:#x}");
    }
    Ok(())
}

/// A directory above a listed path that is a link is refused as a link before its file is
/// stated against any bound, so no size or depth is ever read through the link (CWE-59,
/// larry#592, larry#514).
#[cfg(unix)]
#[test]
fn sim_a_linked_directory_is_refused_before_its_file_is_judged_by_a_bound() -> TestResult {
    for seed in SEEDS {
        let size = Seeded::from_seed(seed).below(4096)?.saturating_add(1);
        let (outside, root) = rooms()?;
        let (into, _state) = rooms()?;
        std::fs::write(outside.join("big"), vec![b'x'; usize::try_from(size)?])?;
        std::os::unix::fs::symlink(&*outside, root.join("d"))?;
        // Every bound is zero, so a bound judged through the link would answer first.
        let limits = Limits {
            files: MAX_FILES,
            bytes: 0,
            depth: 0,
        };
        match copy_entries(&root, &into, &[PathBuf::from("d/big")], limits) {
            Err(ExecError::Author {
                fault: AuthorFault::Symlink,
                ..
            }) => {}
            other => return Err(format!("seed {seed:#x}: not the link refusal: {other:?}").into()),
        }
        assert!(files_beneath(&into)?.is_empty(), "seed {seed:#x}");
    }
    Ok(())
}

/// A file that grows for as long as it is read, counting what it gave out.
struct Growing {
    given: u64,
}

impl std::io::Read for Growing {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        buffer.fill(b'g');
        let given = u64::try_from(buffer.len()).map_err(std::io::Error::other)?;
        self.given = self.given.saturating_add(given);
        Ok(buffer.len())
    }
}

/// larry#514: a source that outgrows its stat is read one byte past what is left and no
/// further, and refused; one that ends within it is copied whole (CWE-367, CWE-400).
#[test]
fn sim_a_source_that_outgrows_its_stat_is_read_one_byte_past_at_most() -> TestResult {
    const LIMIT: u64 = 7_777;
    for seed in 0..BOUND_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let left = rng.below(100_000)?;
        let mut growing = Growing { given: 0 };
        let mut written = Vec::new();
        match copy_bounded(&mut growing, &mut written, left, LIMIT) {
            Err(ExecError::SnapshotTooLarge { what, limit }) => {
                assert_eq!((what, limit), ("bytes", LIMIT), "seed {seed}");
            }
            other => return Err(format!("seed {seed}: not refused: {other:?}").into()),
        }
        let one_past = left.saturating_add(1);
        assert_eq!(growing.given, one_past, "seed {seed}: bytes read");
        assert_eq!(u64::try_from(written.len())?, one_past, "seed {seed}");

        let size = if seed.is_multiple_of(2) {
            left
        } else {
            rng.below(one_past)?
        };
        let source = vec![b'y'; usize::try_from(size)?];
        let mut copy = Vec::new();
        let wrote = copy_bounded(source.as_slice(), &mut copy, left, LIMIT)?;
        assert_eq!(wrote, size, "seed {seed}");
        assert!(copy == source, "seed {seed}: the copy differs");
    }
    Ok(())
}

/// A procfs file reports no length and holds more (proc(5)), which is a file grown after its
/// stat made certain: the copy refuses it by what it reads and holds one byte past the bound.
#[cfg(target_os = "linux")]
#[test]
fn sim_a_file_longer_than_its_stat_is_refused_by_what_is_read() -> TestResult {
    let (_root, into) = rooms()?;
    let limits = Limits {
        files: MAX_FILES,
        bytes: 4,
        depth: MAX_DEPTH,
    };
    let listed = [PathBuf::from("status")];
    match copy_entries(Path::new("/proc/self"), &into, &listed, limits) {
        Err(ExecError::SnapshotTooLarge { what, limit }) => {
            assert_eq!((what, limit), ("bytes", 4));
        }
        other => return Err(format!("not the byte bound: {other:?}").into()),
    }
    let held = std::fs::metadata(into.join("status"))?.len();
    assert_eq!(
        held, 5,
        "the bound and the one byte that proves it was passed"
    );
    Ok(())
}

/// A source that is no regular file once opened is refused before a byte or a name is written,
/// as `std::fs::copy` refused it: a link swapped in after the stat never makes the copy read a
/// device (CWE-367, CWE-59).
#[cfg(unix)]
#[test]
fn sim_a_source_that_is_no_regular_file_is_refused() -> TestResult {
    let (root, into) = rooms()?;
    std::os::unix::fs::symlink("/dev/null", root.join("device"))?;
    std::fs::create_dir(root.join("folder"))?;
    for name in ["device", "folder"] {
        match copy_file(&root.join(name), &into.join(name), 8, 8) {
            Err(ExecError::Workspace(cause)) => {
                assert_eq!(cause.kind(), ErrorKind::InvalidInput, "{name}");
            }
            other => return Err(format!("{name}: {other:?}").into()),
        }
    }
    assert!(files_beneath(&into)?.is_empty(), "a name was written");
    Ok(())
}

/// A copy keeps the permission bits of its file, so a script stays a script and a private
/// file stays private in the workspace a command runs in (chmod(2), CWE-732).
#[cfg(unix)]
#[test]
fn sim_a_copied_file_keeps_its_permission_bits() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    let (root, into) = rooms()?;
    let modes = [0o755_u32, 0o700, 0o600, 0o444];
    let mut listed = Vec::new();
    for mode in modes {
        let name = format!("m{mode:o}");
        std::fs::write(root.join(&name), "x\n")?;
        std::fs::set_permissions(root.join(&name), std::fs::Permissions::from_mode(mode))?;
        listed.push(PathBuf::from(name));
    }
    copy_entries(&root, &into, &listed, Limits::STANDARD)?;
    for (name, mode) in listed.iter().zip(modes) {
        let kept = std::fs::metadata(into.join(name))?.permissions().mode();
        assert_eq!(kept & 0o777, mode, "{}", name.display());
    }
    Ok(())
}
