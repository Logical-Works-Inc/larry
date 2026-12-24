//! The host key every run journal of this host is tagged under (larry#487, ADR 0193)
//! and every receipt signing seed is derived from (larry#501, ADR 0198).
//!
//! The key file is `LARRY_JOURNAL_KEY_FILE`, or `.config/larry/journal.key`
//! under the home directory, and never inside the state directory: whoever
//! reads or writes there must not hold it (RFC 2104). The first run makes it once,
//! owner-only, from 32 random bytes; every later run reads it through the
//! governance reader (no link, bounded). A task's journal is tagged under a key
//! derived from it and the task id, so a journal moved under another task's
//! name does not open. A journal written before records were keyed is read
//! until the first start recovers its state directory whole.

use std::fmt;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};

use super::home_of;
use crate::runtime::error::RuntimeError;
use crate::runtime::journal::{Journal, JournalKey};
use lgwks_macros::Error;

use crate::governance::read::{ReadFault, open_regular, read_open};

/// The variable naming the key file.
const KEY_FILE_VARIABLE: &str = "LARRY_JOURNAL_KEY_FILE";
/// The key file under the home directory when the variable is unset.
const DEFAULT_KEY_FILE: &str = ".config/larry/journal.key";
/// Separates a task's journal key from every other use of the host key.
const TASK_DOMAIN: &[u8] = b"larry.journal.key.v1\0";
/// The longest key file: 32 bytes as hex digits and one newline.
const MAX_KEY_FILE: u64 = 65;
/// Between a key file's name and a mark's digest: the whole name is
/// `<key file>.adopted.<64 hex digits>`.
const ADOPTED_SUFFIX: &str = ".adopted.";
/// The hex digits of a mark's digest (BLAKE3, 32 bytes).
const MARK_DIGEST_DIGITS: usize = 64;
/// The most marks one start's prune reads (larry#913, ADR 0256): a scan past it
/// would let one crowded directory grow a start's cost without bound.
const MAX_PRUNE_MARKS: usize = 1024;
/// The most bytes one mark's content is read with: it names one path.
const MAX_MARK_BYTES: u64 = 4096;

/// Why the host's journal key could not be used.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum KeyFault {
    /// The key file is named relatively, or climbs with `..`.
    #[error("{} is not an absolute path without `..`", path.display())]
    NotAbsolute {
        /// The key file as named.
        path: PathBuf,
    },
    /// The key file is inside the state directory.
    #[error("{} is inside the state directory, whose writer must not hold the key", path.display())]
    InsideState {
        /// The key file.
        path: PathBuf,
    },
    /// No variable names the file and there is no home directory to keep it in.
    #[error("there is no home directory to keep the key in; name a file")]
    NoHome,
    /// The key file or its directory could not be read or made.
    #[error("{}: {cause}", path.display())]
    Io {
        /// The key file.
        path: PathBuf,
        /// Why the system refused it.
        #[source]
        cause: io::Error,
    },
    /// The name is a link, a directory, a FIFO or a device.
    #[error("{} is not a plain file reached through no link", path.display())]
    NotPlain {
        /// The key file.
        path: PathBuf,
    },
    /// Another user can read or write the key file.
    #[error("{} is readable by other users; make it mode 0600", path.display())]
    Exposed {
        /// The key file.
        path: PathBuf,
    },
    /// The file is longer than a key.
    #[error("{} does not hold 64 hex digits", path.display())]
    TooLong {
        /// The key file.
        path: PathBuf,
    },
    /// The file holds bytes that are not text.
    #[error("{} does not hold 64 hex digits: {cause}", path.display())]
    NotText {
        /// The key file.
        path: PathBuf,
        /// Where the bytes stop being text.
        #[source]
        cause: std::str::Utf8Error,
    },
    /// The file holds text that is not 32 bytes of hex.
    #[error("{} does not hold 64 hex digits: {cause}", path.display())]
    NotHex {
        /// The key file.
        path: PathBuf,
        /// Why it does not decode.
        #[source]
        cause: lgwks_std::hex::DecodeError,
    },
    /// The system gave no random bytes; there is no weaker fallback.
    #[error("no random bytes for a new key: {0}")]
    Random(#[source] lgwks_std::random::EntropyError),
}

/// The 32 bytes only this host holds.
pub(crate) struct HostKey {
    /// The key itself.
    bytes: [u8; 32],
    /// The file it was read from; `None` for a key made in memory.
    file: Option<PathBuf>,
    /// While a state directory is being adopted: the mark that ends the
    /// adoption, and the directory the mark names.
    adopting: Option<(PathBuf, PathBuf)>,
}

impl fmt::Debug for HostKey {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("HostKey(..)")
    }
}

impl HostKey {
    /// The host key made of `bytes`.
    pub(crate) const fn new(bytes: [u8; 32]) -> Self {
        Self {
            bytes,
            file: None,
            adopting: None,
        }
    }

    /// The key a start recovers `state` with. Until a start has recovered that
    /// directory whole, a journal written there before records were keyed is
    /// still read; the mark that says it was is kept beside the key file, which
    /// the directory's writer cannot reach (larry#487). A key made in memory
    /// adopts nothing.
    ///
    /// # Errors
    ///
    /// [`KeyFault::Io`] when the mark cannot be asked for, so an unreadable key
    /// directory never reads as "not adopted"; [`KeyFault::NotPlain`] for a key
    /// file with no name.
    pub(crate) fn for_start(&self, state: &Path) -> Result<Self, KeyFault> {
        let mut key = Self::new(self.bytes);
        let Some(file) = self.file.as_deref() else {
            return Ok(key);
        };
        let Some(own) = file.file_name() else {
            return Err(KeyFault::NotPlain {
                path: file.to_path_buf(),
            });
        };
        let mark = file.with_file_name(mark_name(own, state));
        key.file = Some(file.to_path_buf());
        if !mark.try_exists().map_err(|cause| io_fault(&mark, cause))? {
            key.adopting = Some((mark, state.to_path_buf()));
        }
        Ok(key)
    }

    /// Ends the adoption of the state directory [`HostKey::for_start`] named:
    /// from here on its journals open only keyed. Starts that end it at once
    /// all succeed. The mark carries the state directory's path as its content,
    /// so a later start can prune the marks of directories that are gone
    /// (larry#913, ADR 0256); a path that is not text carries none.
    ///
    /// # Errors
    ///
    /// [`KeyFault::Io`] when the mark cannot be made, so a directory never
    /// stays open to unkeyed journals unnoticed.
    pub(crate) fn end_adoption(&self) -> Result<(), KeyFault> {
        let adopting = self
            .adopting
            .as_ref()
            .map(|adopting| (adopting.0.as_path(), adopting.1.as_path()));
        let Some((mark, state)) = adopting else {
            return Ok(());
        };
        match owner_only::new_file(mark) {
            Ok(mut file) => {
                if let Some(text) = state.to_str() {
                    file.write_all(text.as_bytes())
                        .and_then(|()| file.sync_all())
                        .map_err(|cause| io_fault(mark, cause))?;
                }
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(cause) => Err(io_fault(mark, cause)),
        }
    }

    /// Prunes the adoption marks whose state directory no longer exists
    /// (larry#913): at most [`MAX_PRUNE_MARKS`] of this key file's directory,
    /// in name order, so one start's cost is bounded however crowded the
    /// directory grew. A mark that names no directory, or one whose directory
    /// cannot be asked for, is kept: the prune removes only what it can prove
    /// gone, and the operator clears the rest.
    ///
    /// # Errors
    ///
    /// [`KeyFault::Io`] when the directory cannot be listed or a lost mark
    /// cannot be removed.
    pub(crate) fn prune_lost(&self) -> Result<(), KeyFault> {
        let Some(file) = self.file.as_deref() else {
            return Ok(());
        };
        let (Some(directory), Some(own)) = (file.parent(), file.file_name()) else {
            return Ok(());
        };
        let mut prefix = own.to_os_string();
        prefix.push(ADOPTED_SUFFIX);
        let mut marks = Vec::new();
        for entry in fs::read_dir(directory).map_err(|cause| io_fault(directory, cause))? {
            let entry = entry.map_err(|cause| io_fault(directory, cause))?;
            let name = entry.file_name();
            let bytes = name.as_encoded_bytes();
            let suffix = bytes.len().checked_sub(prefix.as_encoded_bytes().len());
            let is_mark =
                bytes.starts_with(prefix.as_encoded_bytes()) && suffix == Some(MARK_DIGEST_DIGITS);
            if is_mark {
                marks.push(entry.path());
            }
        }
        marks.sort();
        for mark in marks.into_iter().take(MAX_PRUNE_MARKS) {
            let Some(state) = read_mark_state(&mark)? else {
                continue;
            };
            // A mark whose content is not the directory its own name digests
            // is kept: an edited mark cannot unseal a live directory's journals.
            if mark.file_name() != Some(mark_name(own, &state).as_os_str()) {
                continue;
            }
            // A directory the start cannot ask for is kept: the prune removes
            // only what it can prove gone (larry#913, ADR 0256).
            if matches!(state.try_exists(), Ok(false)) {
                match fs::remove_file(&mark) {
                    Ok(()) => {}
                    Err(cause) if cause.kind() == io::ErrorKind::NotFound => {}
                    Err(cause) => return Err(io_fault(&mark, cause)),
                }
            }
        }
        Ok(())
    }

    /// The key in the file `read` names, or the one under the home directory,
    /// made when it is not there yet. `state` is the canonical state directory
    /// the file must stay out of.
    ///
    /// # Errors
    ///
    /// The [`KeyFault`] naming why the file cannot hold this host's key.
    pub(crate) fn from_env(
        read: &dyn Fn(&str) -> Option<String>,
        state: &Path,
    ) -> Result<Self, KeyFault> {
        let path = file_of(read, state)?;
        if stored(&path)?.is_none() {
            make(&path)?;
        }
        Self::held(path)
    }

    /// The key already in that file: a read never makes one (larry#501).
    ///
    /// # Errors
    ///
    /// As [`HostKey::from_env`]; a host with no key file is [`KeyFault::Io`] naming it.
    pub(crate) fn existing(
        read: &dyn Fn(&str) -> Option<String>,
        state: &Path,
    ) -> Result<Self, KeyFault> {
        Self::held(file_of(read, state)?)
    }

    /// The key the file at `path` holds; no file is [`KeyFault::Io`].
    fn held(path: PathBuf) -> Result<Self, KeyFault> {
        let mut key =
            stored(&path)?.ok_or_else(|| io_fault(&path, io::ErrorKind::NotFound.into()))?;
        key.file = Some(path);
        Ok(key)
    }

    /// The file the key was read from, which no confined command may read (larry#744);
    /// `None` for a key made in memory.
    pub(crate) fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// The 32 bytes `message` derives under this key (keyed BLAKE3). Every caller
    /// opens its message with a domain of its own, so no two uses share a value.
    pub(crate) fn derive(&self, message: &[u8]) -> lgwks_std::hash::Digest {
        lgwks_std::hash::keyed(&self.bytes, message)
    }

    /// Opens the journal at `path` under the key of the task it is named for.
    ///
    /// # Errors
    ///
    /// As [`Journal::open`]; a path with no name is no task's journal, so it is
    /// [`RuntimeError::JournalUnauthenticated`].
    pub(crate) fn open(&self, path: &Path, capacity: usize) -> Result<Journal, RuntimeError> {
        let Some(task) = path.file_stem() else {
            return Err(RuntimeError::JournalUnauthenticated { index: 0 });
        };
        let message = [TASK_DOMAIN, task.as_encoded_bytes()].concat();
        let key = JournalKey::new(*self.derive(&message).as_bytes());
        match self.adopting {
            Some(_) => Journal::adopt(path, capacity, &key),
            None => Journal::open(path, capacity, &key),
        }
    }
}

/// The adopted-mark name of key file `own` for the state directory `state`:
/// the key file's own name, `.adopted.`, then the hex BLAKE3 of the path bytes.
fn mark_name(own: &std::ffi::OsStr, state: &Path) -> std::ffi::OsString {
    let directory = lgwks_std::hash::blake3(state.as_os_str().as_encoded_bytes());
    let mut name = own.to_os_string();
    name.push(ADOPTED_SUFFIX);
    name.push(lgwks_std::hex::encode(directory.as_bytes()));
    name
}

/// A [`KeyFault::Io`] naming `path`.
fn io_fault(path: &Path, cause: io::Error) -> KeyFault {
    KeyFault::Io {
        path: path.to_path_buf(),
        cause,
    }
}

/// The state directory path a mark's content names, when it names one: a mark
/// an older binary wrote (empty) or one whose content is not text names none,
/// and a prune keeps both (larry#913).
fn read_mark_state(mark: &Path) -> Result<Option<PathBuf>, KeyFault> {
    let file = match fs::File::open(mark) {
        Ok(file) => file,
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(cause) => return Err(io_fault(mark, cause)),
    };
    let mut text = Vec::new();
    file.take(MAX_MARK_BYTES)
        .read_to_end(&mut text)
        .map_err(|cause| io_fault(mark, cause))?;
    match String::from_utf8(text) {
        Ok(text) => Ok((!text.is_empty()).then(|| PathBuf::from(text))),
        Err(_bytes) => Ok(None),
    }
}

/// The key file `read` names, or the one under the home directory: absolute, without
/// `..` and outside `state`.
fn file_of(read: &dyn Fn(&str) -> Option<String>, state: &Path) -> Result<PathBuf, KeyFault> {
    let set = |name: &str| read(name).filter(|value| !value.is_empty());
    let path = match set(KEY_FILE_VARIABLE) {
        Some(named) => PathBuf::from(named),
        None => match home_of(read) {
            Some(home) => PathBuf::from(home),
            None => std::env::home_dir().ok_or(KeyFault::NoHome)?,
        }
        .join(DEFAULT_KEY_FILE),
    };
    let climbs = path.components().any(|part| part == Component::ParentDir);
    if !path.is_absolute() || climbs {
        return Err(KeyFault::NotAbsolute { path });
    }
    if resolves_into(&path, state).map_err(|cause| io_fault(&path, cause))? {
        return Err(KeyFault::InsideState { path });
    }
    Ok(path)
}

/// Whether `path` lands inside `state` once the part of it that exists is
/// resolved.
fn resolves_into(path: &Path, state: &Path) -> io::Result<bool> {
    for ancestor in path.ancestors().skip(1) {
        match fs::canonicalize(ancestor) {
            Ok(real) => {
                let rest = path.strip_prefix(ancestor).map_err(io::Error::other)?;
                return Ok(real.join(rest).starts_with(state));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path.starts_with(state))
}

/// The key the file at `path` holds, or `None` when there is no file.
fn stored(path: &Path) -> Result<Option<HostKey>, KeyFault> {
    let named = || path.to_path_buf();
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(KeyFault::NotPlain { path: named() });
    };
    let refused = |fault: ReadFault| match fault {
        ReadFault::Missing(cause) | ReadFault::Unreadable(cause) => io_fault(path, cause),
        ReadFault::Symlink | ReadFault::NotRegular { .. } => KeyFault::NotPlain { path: named() },
        ReadFault::TooLarge { .. } => KeyFault::TooLong { path: named() },
    };
    let file = match open_regular(directory, Path::new(name), |_| Ok(())) {
        Ok((_, file)) => file,
        Err(ReadFault::Missing(_)) => return Ok(None),
        Err(fault) => return Err(refused(fault)),
    };
    let metadata = file.metadata().map_err(|cause| io_fault(path, cause))?;
    if !owner_only::holds(&metadata) {
        return Err(KeyFault::Exposed { path: named() });
    }
    let bytes = read_open(&file, MAX_KEY_FILE, || Ok(())).map_err(refused)?;
    let text = std::str::from_utf8(&bytes).map_err(|cause| KeyFault::NotText {
        path: path.to_path_buf(),
        cause,
    })?;
    let digits = match text.strip_suffix('\n') {
        Some(line) => line,
        None => text,
    };
    let mut decoded = [0_u8; 32];
    lgwks_std::hex::decode_into(digits, &mut decoded).map_err(|cause| KeyFault::NotHex {
        path: path.to_path_buf(),
        cause,
    })?;
    Ok(Some(HostKey::new(decoded)))
}

/// Makes the key file once: written whole beside its name, owner-only, then
/// linked into place. A link never replaces, so a start that loses the race
/// reads the key the winner made.
fn make(path: &Path) -> Result<(), KeyFault> {
    let Some(directory) = path.parent() else {
        return Err(KeyFault::NotPlain {
            path: path.to_path_buf(),
        });
    };
    let fault = |cause: io::Error| io_fault(path, cause);
    owner_only::directory(directory).map_err(fault)?;
    let drawn = lgwks_std::random::bytes::<32>().map_err(KeyFault::Random)?;
    let name = lgwks_std::random::bytes::<8>().map_err(KeyFault::Random)?;
    let part = directory.join(format!(".journal.key.{}", lgwks_std::hex::encode(name)));
    let mut file = owner_only::new_file(&part).map_err(fault)?;
    let linked = file
        .write_all(lgwks_std::hex::encode(drawn).as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| match fs::hard_link(&part, path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        });
    let removed = fs::remove_file(&part);
    linked.and(removed).map_err(fault)
}

/// The owner-only modes the key file and its directory are made and read under.
#[cfg(unix)]
mod owner_only {
    use std::fs::{DirBuilder, File, Metadata, OpenOptions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
    use std::path::Path;

    /// Makes `path` and any missing parent, each readable by its owner alone.
    pub(super) fn directory(path: &Path) -> io::Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(path)
    }

    /// A new file at `path` only its owner reads; an existing name is refused.
    pub(super) fn new_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }

    /// Whether no other user may read or write the file.
    pub(super) fn holds(metadata: &Metadata) -> bool {
        metadata.permissions().mode() & 0o077 == 0
    }
}

/// A system with no owner-only mode keeps no key: every step refuses.
#[cfg(not(unix))]
mod owner_only {
    use std::fs::{File, Metadata};
    use std::io;
    use std::path::Path;

    /// The refusal of a system that cannot keep a file from other users.
    fn refused() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, "no owner-only file mode here")
    }

    /// Refused.
    pub(super) fn directory(_path: &Path) -> io::Result<()> {
        Err(refused())
    }

    /// Refused.
    pub(super) fn new_file(_path: &Path) -> io::Result<File> {
        Err(refused())
    }

    /// No file here can be shown to be its owner's alone.
    pub(super) const fn holds(_metadata: &Metadata) -> bool {
        false
    }
}

/// Seeded simulations of the key marks a start leaves (larry#913).
#[cfg(all(test, unix))]
#[path = "sim_key_marks.rs"]
mod sim;
