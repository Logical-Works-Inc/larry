//! The bounded reader against another program that changes the tree under it (larry#1068): a
//! folder swapped for a link, a folder renamed while it is held, a file held shut, a path past
//! 260 characters and the spellings Windows reads as one name.
//! Source: CWE-59, CWE-367 and Microsoft, "Naming Files, Paths, and Namespaces". Requirement: a
//! read returns the bytes of a file inside the tree or a typed refusal, never what a link leads to.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::read::{self, ReadFault};
use super::sim_support::{Scratch, SimError, SimResult};
use crate::os_names::{link_dir, plain_path, while_shut};

/// Most bytes a read here takes.
const LIMIT: u64 = 4096;

/// Fewest reads and swaps a race runs, and the reads after which it stops waiting for a swap.
const READS: usize = 2_000;
/// See [`READS`].
const SWAPS: u64 = 50;
/// See [`READS`].
const MOST_READS: usize = 100_000;

/// A tree whose `sub/file.txt` is `good`, beside a folder outside it whose `file.txt` is `secret`.
fn guarded(tag: &str) -> Result<(Scratch, PathBuf, PathBuf), SimError> {
    let scratch = Scratch::new(tag)?;
    scratch.write("tree/sub/file.txt", b"good")?;
    scratch.write("outside/file.txt", b"secret")?;
    let (tree, outside) = (scratch.path().join("tree"), scratch.path().join("outside"));
    Ok((scratch, tree, outside))
}

/// A link to a folder is refused by name where a folder belongs, and one put in the place of the
/// held folder between the check and the open changes nothing: the read is of the folder it
/// opened. On Windows each link is a junction, which any user may make.
#[test]
fn sim_a_folder_swapped_for_a_link_is_never_read_through() -> SimResult {
    let (_scratch, tree, outside) = guarded("reader-swap")?;
    let named = Path::new("sub/file.txt");
    let (sub, aside) = (tree.join("sub"), tree.join("aside"));
    let read = read::read_bounded_with(&tree, named, LIMIT, |_| {
        // Windows may refuse to rename a folder in use, and then there is no swap to survive.
        if fs::rename(&sub, &aside).is_ok() {
            link_dir(&outside, &sub)?;
        }
        Ok(())
    });
    assert!(matches!(&read, Ok(bytes) if bytes == b"good"), "{read:?}");
    if !aside.exists() {
        fs::rename(&sub, &aside)?;
        link_dir(&outside, &sub)?;
    }
    let read = read::read_bounded(&tree, named, LIMIT);
    assert!(matches!(read, Err(ReadFault::Symlink)), "{read:?}");
    Ok(())
}

/// Renames `from` to `to`, again while Windows refuses it because a read holds the folder, until
/// the race is `over`.
fn renamed(from: &Path, to: &Path, over: &AtomicBool) -> bool {
    while !over.load(Ordering::Relaxed) {
        if fs::rename(from, to).is_ok() {
            return true;
        }
    }
    false
}

/// CWE-367: one thread swaps the folder and a link to another for as long as the reads run. Each
/// read is the folder's file or a refusal, whatever step the swap was at.
#[test]
fn sim_a_racing_swap_never_reads_through_the_link() -> SimResult {
    let (_scratch, tree, outside) = guarded("reader-race")?;
    let (sub, aside, link) = (tree.join("sub"), tree.join("aside"), tree.join("link"));
    link_dir(&outside, &link)?;
    let (over, swaps) = (AtomicBool::new(false), AtomicU64::new(0));
    let leaked = std::thread::scope(|scope| {
        let swapper = std::thread::Builder::new().spawn_scoped(scope, || {
            while renamed(&sub, &aside, &over)
                && renamed(&link, &sub, &over)
                && renamed(&sub, &link, &over)
                && renamed(&aside, &sub, &over)
            {
                swaps.fetch_add(1, Ordering::Relaxed);
            }
        });
        let leaked = (0..MOST_READS)
            .take_while(|&reads| reads < READS || swaps.load(Ordering::Relaxed) < SWAPS)
            .filter_map(|_| read::read_bounded(&tree, Path::new("sub/file.txt"), LIMIT).ok())
            .find(|bytes| bytes != b"good");
        over.store(true, Ordering::Relaxed);
        swapper.map(|_running| leaked)
    })?;
    assert_eq!(leaked, None, "a read went through the link");
    assert_ne!(swaps.load(Ordering::Relaxed), 0, "nothing was swapped");
    Ok(())
}

/// A file another program holds shut is a typed refusal that keeps the system's cause, and reads
/// once it is let go. A read-only file reads.
#[test]
fn sim_a_file_in_use_is_refused_and_a_read_only_one_is_read() -> SimResult {
    let scratch = Scratch::new("reader-in-use")?;
    scratch.write("file.txt", b"good")?;
    let file = scratch.path().join("file.txt");
    let read = || read::read_bounded(scratch.path(), Path::new("file.txt"), LIMIT);
    let shut = while_shut(&file, read)?;
    assert!(
        matches!(&shut, Err(ReadFault::Unreadable(cause)) if cause.raw_os_error().is_some()),
        "{shut:?}"
    );
    let open = fs::metadata(&file)?.permissions();
    let mut only = open.clone();
    only.set_readonly(true);
    fs::set_permissions(&file, only)?;
    let read = read();
    fs::set_permissions(&file, open)?;
    assert!(matches!(&read, Ok(bytes) if bytes == b"good"), "{read:?}");
    Ok(())
}

/// A file past the 260 characters `MAX_PATH` allows is read, whether the root has the `\\?\`
/// prefix that lifts that bound or not: beneath the root nothing is opened by a path.
#[test]
fn sim_a_long_path_reads_from_either_spelling_of_the_root() -> SimResult {
    let scratch = Scratch::new("reader-long")?;
    let deep: PathBuf = std::iter::repeat_n("d".repeat(60), 6).collect();
    let named = deep.join("file.txt");
    fs::create_dir_all(scratch.path().join(&deep))?;
    fs::write(scratch.path().join(&named), b"far")?;
    for root in [scratch.path().to_path_buf(), plain_path(scratch.path())] {
        let read = read::read_bounded(&root, &named, LIMIT);
        assert!(
            matches!(&read, Ok(bytes) if bytes == b"far"),
            "{}: {read:?}",
            root.display()
        );
    }
    Ok(())
}

/// Windows opens one entry by its name in any case and by its 8.3 name: the reader judges the
/// entry and not the spelling, so a link stays a link. A stream, a device and a trailing dot or
/// space are no name at all.
#[cfg(windows)]
#[test]
fn sim_every_spelling_of_a_link_is_the_link() -> SimResult {
    use crate::executor::sim_tree::has_short_name;

    let (_scratch, tree, outside) = guarded("reader-spelling")?;
    let read = |named: &str| read::read_bounded(&tree, Path::new(named), LIMIT);
    for odd in [
        "sub/file.txt:stream",
        "sub/file.txt::$DATA",
        "sub/file.txt.",
        "sub/file.txt ",
        "sub./file.txt",
        "NUL",
        "sub/con",
    ] {
        let refused = read(odd);
        assert!(
            matches!(refused, Err(ReadFault::Unreadable(_))),
            "{odd:?}: {refused:?}"
        );
    }
    link_dir(&outside, tree.join("a-long-link-name"))?;
    let cased = read("SUB/File.TXT");
    assert!(matches!(&cased, Ok(bytes) if bytes == b"good"), "{cased:?}");
    let cased = read("A-Long-Link-Name/file.txt");
    assert!(matches!(cased, Err(ReadFault::Symlink)), "{cased:?}");
    let there = has_short_name(&tree, "A-LONG~1", "the reader")?;
    let short = read("A-LONG~1/file.txt");
    assert!(
        if there {
            matches!(short, Err(ReadFault::Symlink))
        } else {
            matches!(short, Err(ReadFault::Missing(_)))
        },
        "{short:?}"
    );
    Ok(())
}
