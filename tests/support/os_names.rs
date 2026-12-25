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

/// `path` as a program that reads no `\\?\` prefix takes it, such as `cmd` and git on Windows.
pub(crate) fn plain_path(path: &Path) -> std::path::PathBuf {
    let bare = path
        .to_str()
        .and_then(|text| text.strip_prefix(r"\\?\"))
        .filter(|text| !text.starts_with("UNC"));
    bare.map_or_else(|| path.to_path_buf(), std::path::PathBuf::from)
}

/// Makes `link` lead to the directory `target`: a symbolic link, or on Windows the junction
/// any user may make, which no privilege guards.
pub(crate) fn link_dir(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    // `cmd` reads a `/` in a path as a switch, so each path is put together again.
    let whole = |path: &Path| -> std::path::PathBuf { plain_path(path).components().collect() };
    let (target, link) = (whole(target.as_ref()), whole(link.as_ref()));
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    {
        // `mklink` stores the target as it is given.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &target])
            .output()?;
        // Wine answers success and makes nothing.
        if made.status.success() && link.symlink_metadata().is_ok() {
            Ok(())
        } else {
            Err(io::Error::other(format!("mklink /J refused: {made:?}")))
        }
    }
}

/// Runs `body` while `path` cannot be read: on Unix its mode bits are gone, on Windows another
/// handle holds it open and shares nothing, as a program that has the file open may.
pub(crate) fn while_shut<T>(path: &Path, body: impl FnOnce() -> T) -> io::Result<T> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let open = std::fs::metadata(path)?.permissions();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000))?;
        let answer = body();
        std::fs::set_permissions(path, open)?;
        Ok(answer)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        /// `FILE_FLAG_BACKUP_SEMANTICS`, with which a directory opens too.
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(BACKUP_SEMANTICS)
            .open(path)?;
        let answer = body();
        drop(held);
        Ok(answer)
    }
}
