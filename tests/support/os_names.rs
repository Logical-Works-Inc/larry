//! What a test asks a file system for and each platform spells its own way: a symbolic link and a
//! name that is not text (larry#1068). Shared by the library's tests and the integration binary.

use std::ffi::OsString;
use std::io;
use std::path::Path;

/// Makes `link` a symbolic link to `target`, which need not exist. Windows has one call for a
/// link to a directory and one for a link to a file, and takes an elevated account or developer
/// mode for either; the hosted runner has the first.
pub(crate) fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    let (target, link) = (target.as_ref(), link.as_ref());
    // Windows keeps the text as it is given and reads no `/` in it: such a link leads nowhere.
    #[cfg(windows)]
    let spelled = std::path::PathBuf::from_iter(target.components());
    #[cfg(windows)]
    let target = spelled.as_path();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let made = {
        let beside = link
            .parent()
            .map_or_else(|| target.to_path_buf(), |parent| parent.join(target));
        if beside.is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    };
    made
}

/// `prefix` and then what no text holds: a byte UTF-8 never has, or on Windows half of a
/// surrogate pair.
pub(crate) fn not_text(prefix: &str) -> OsString {
    let mut name = OsString::from(prefix);
    #[cfg(unix)]
    let broken: OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![0xFF]);
    #[cfg(windows)]
    let broken: OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0xD800]);
    name.push(broken);
    name
}
