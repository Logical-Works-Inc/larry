//! The owner and mode rule every part of a system tool's path must pass (larry#1032, CWE-427).
//! An unprivileged test cannot make a root-owned directory a group or other user may write, so
//! the rule is judged here over every owner, write bit, sticky bit and link, the cases a
//! `root:admin 775` `/usr/local` on a Mac and a world-writable `/tmp` are.

use super::root_only;

/// Owners: root, a system account, a person and nobody.
const OWNERS: [u32; 4] = [0, 1, 501, 65534];

/// Root alone may trust an entry, and then only one no group or other user may write, sticky or
/// not; a link counts by its owner, since its own mode means nothing. Bug caught: a rule that
/// checks only the other-write bit, or only the owner, trusts a group-writable root directory.
#[test]
fn only_root_owned_entries_no_one_else_may_write_are_root_only() {
    let mut judged = 0_u32;
    for uid in OWNERS {
        for group_writes in [false, true] {
            for others_write in [false, true] {
                for sticky in [false, true] {
                    for link in [false, true] {
                        let mut mode = 0o755;
                        if group_writes {
                            mode |= 0o020;
                        }
                        if others_write {
                            mode |= 0o002;
                        }
                        if sticky {
                            mode |= 0o1000;
                        }
                        let trusted = uid == 0 && (link || !(group_writes || others_write));
                        assert_eq!(
                            root_only(uid, mode, link),
                            trusted,
                            "uid {uid}, mode {mode:o}, link {link}"
                        );
                        judged += 1;
                    }
                }
            }
        }
    }
    assert_eq!(judged, 64, "every combination is judged");
    assert!(root_only(0, 0o755, false), "the system's own /usr/bin");
    assert!(!root_only(0, 0o775, false), "a root:admin 775 /usr/local");
    assert!(!root_only(0, 0o1777, false), "a world-writable /tmp");
}
