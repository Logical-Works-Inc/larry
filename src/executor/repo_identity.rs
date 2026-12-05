//! The one home of a repository's identity (larry#496): the path the kernel resolves it to,
//! never its spelling. A link, a `..` segment, a trailing slash and, on a case-insensitive
//! volume, a letter case settle to one identity. A path that cannot be resolved has no
//! identity, so it is refused typed and nothing binds, stores or clones it by name (CWE-59,
//! CWE-367, ADR 0176).

use std::path::{Path, PathBuf};

use crate::contracts::binding::{BindingError, BindingField};

/// The identity `repo` resolves to now.
///
/// # Errors
///
/// The filesystem's own refusal: a missing path, a dangling link or an unreadable directory.
pub(super) fn resolve(repo: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(repo)
}

/// The identity the owner binds for `repo`, a path authorization already resolved. It must
/// still resolve to itself, so a path removed or swapped for a link since then binds nothing.
///
/// # Errors
///
/// [`BindingError::Unresolved`] when the path no longer resolves, and
/// [`BindingError::Changed`] when it resolves to another path than its own name.
pub(super) fn bound(repo: &Path) -> Result<PathBuf, BindingError> {
    let identity = resolve(repo).map_err(|cause| BindingError::Unresolved {
        field: BindingField::Resource,
        kind: cause.kind(),
    })?;
    // Bytes, not `Path` equality: components would read `repo/` and `repo` as one name.
    if identity.as_os_str() != repo.as_os_str() {
        return Err(BindingError::Changed {
            field: BindingField::Symlink,
        });
    }
    Ok(identity)
}
