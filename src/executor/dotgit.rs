//! Whether a file name can open the folder `.git` (larry#1071, ADR 0271): the one answer
//! every guard of a write, a copy, a search and an export asks, on every platform.
//!
//! A name is not one spelling. HFS+ passes over some code points and letter case
//! (CVE-2014-9390); Windows, and an NTFS or SMB volume mounted elsewhere, also opens `.git` as
//! `git~1`, with trailing spaces and dots, and as a stream of itself after a colon
//! (CVE-2019-1352, CVE-2019-1353). The rules are git's own: `is_ntfs_dotgit` in `path.c`,
//! `is_hfs_dotgit` and `next_hfs_char` in `utf8.c`, and the components of `verify_path` in
//! `read-cache.c`. A name git accepts under `core.protectNTFS` and `core.protectHFS` is
//! accepted here, but for what [`reaches_git`] names as stricter.

use std::ffi::OsStr;

/// What git reads as the folder on NTFS: its name, and the 8.3 name NTFS gives it, since
/// git makes `.git` the first entry of a work tree.
const NTFS_NAMES: [&[u8]; 2] = [b".git", b"git~1"];

/// Whether `name`, one component of a path, can open `.git` on some file system.
///
/// A backslash ends a component, as Windows reads it. Two things are stricter than git: both
/// file systems' rules hold on every platform, since a volume of either can be mounted on any,
/// and the HFS+ rule is asked again after each backslash, where git asks only the NTFS one.
pub(crate) fn reaches_git<N: AsRef<OsStr> + ?Sized>(name: &N) -> bool {
    name.as_ref()
        .as_encoded_bytes()
        .split(|&byte| byte == b'\\')
        .any(|part| ntfs_dotgit(part) || hfs_dotgit(part))
}

/// Git's `is_ntfs_dotgit`: one of [`NTFS_NAMES`], then only spaces and dots up to the end or
/// to the colon of a stream.
fn ntfs_dotgit(part: &[u8]) -> bool {
    NTFS_NAMES.iter().any(|name| {
        part.split_at_checked(name.len())
            .is_some_and(|(head, tail)| {
                head.eq_ignore_ascii_case(name)
                    && tail
                        .iter()
                        .find(|&&byte| !matches!(byte, b' ' | b'.'))
                        .is_none_or(|&byte| byte == b':')
            })
    })
}

/// Git's `is_hfs_dotgit`: `.git` with any ignored code point before, between or after its
/// letters. Bytes git cannot decode end the name for it, so they do here.
fn hfs_dotgit(part: &[u8]) -> bool {
    let mut rest = heeded(part);
    for letter in b".git" {
        match rest.split_first() {
            Some((first, tail)) if first.eq_ignore_ascii_case(letter) => rest = heeded(tail),
            _ => return false,
        }
    }
    rest.is_empty() || undecodable(rest)
}

/// `text` from its first code point HFS+ does not ignore. The ignored ones are git's list:
/// U+200C to U+200F, U+202A to U+202E, U+206A to U+206F and U+FEFF, in UTF-8.
const fn heeded(mut text: &[u8]) -> &[u8] {
    while let [0xE2, 0x80, 0x8C..=0x8F | 0xAA..=0xAE, ref tail @ ..]
    | [0xE2, 0x81, 0xAA..=0xAF, ref tail @ ..]
    | [0xEF, 0xBB, 0xBF, ref tail @ ..] = *text
    {
        text = tail;
    }
    text
}

/// Whether git's `pick_one_utf8_char` refuses the start of `text`: malformed UTF-8, U+FFFE or
/// U+FFFF.
fn undecodable(text: &[u8]) -> bool {
    matches!(text, [0xEF, 0xBF, 0xBE | 0xBF, ..])
        || text
            .utf8_chunks()
            .next()
            .is_some_and(|chunk| chunk.valid().is_empty())
}

/// The families of names every guard is held to.
#[cfg(test)]
#[path = "sim_dotgit_names.rs"]
pub(crate) mod names;

/// The families of names against git itself, and each guard that asks (larry#1071).
#[cfg(all(test, unix))]
#[path = "sim_dotgit.rs"]
pub(crate) mod sim;
