//! The certificate and key `larry serve` ends TLS with (larry#505, ADR 0192), as the estate's
//! app edge reads them (larry#930, ADR 0264).
//!
//! Both are read once, at start, from the two paths the settings name. A file must be a regular
//! file of at most [`MAX_PEM_BYTES`], opened without blocking, so a FIFO or a device named by
//! mistake is refused and never read. A link is followed, as certificate renewers publish
//! through links. The bytes go to [`Tls::from_pem`], which parses the chain and key and refuses a
//! pair that does not go together before the edge binds anything. A refusal names the variable
//! and the path, and never a byte of the file.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use lgwks_runtime::app::{AppError, Tls, TlsRefusal};

use super::ServeError;

/// The variable naming the certificate chain's PEM file.
pub(super) const CERT_VAR: &str = "LARRY_SERVE_TLS_CERT";

/// The variable naming the private key's PEM file.
pub(super) const KEY_VAR: &str = "LARRY_SERVE_TLS_KEY";

/// The most bytes read from either file: a long chain is a few tens of kilobytes.
const MAX_PEM_BYTES: usize = 262_144;

/// One byte past [`MAX_PEM_BYTES`], so a larger file is seen as larger.
const READ_LIMIT: u64 = 262_145;

/// The scheme the serving line announces: `https` with a certificate and `http` without one.
pub(super) fn scheme<T>(tls: &Option<T>) -> &'static str {
    if tls.is_some() { "https" } else { "http" }
}

/// The estate's TLS settings from `read`: `None` when neither path is set.
///
/// # Errors
///
/// [`ServeError::TlsHalf`] for one path without the other, [`ServeError::TlsRead`] for a file
/// that cannot be read, [`ServeError::TlsPem`] for one that is not a readable regular file of
/// the bound, and [`ServeError::TlsRefused`] for the part [`Tls::from_pem`] refused.
pub(super) fn load(read: &impl Fn(&str) -> Option<String>) -> Result<Option<Tls>, ServeError> {
    let (cert, key) = match (read(CERT_VAR), read(KEY_VAR)) {
        (None, None) => return Ok(None),
        (Some(cert), Some(key)) => (PathBuf::from(cert), PathBuf::from(key)),
        (Some(_), None) => {
            return Err(ServeError::TlsHalf {
                set: CERT_VAR,
                unset: KEY_VAR,
            });
        }
        (None, Some(_)) => {
            return Err(ServeError::TlsHalf {
                set: KEY_VAR,
                unset: CERT_VAR,
            });
        }
    };
    let chain = read_pem(CERT_VAR, &cert)?;
    let private = read_pem(KEY_VAR, &key)?;
    match Tls::from_pem(&chain, &private) {
        Ok(tls) => Ok(Some(tls)),
        Err(cause) => Err(refused(&cause)),
    }
}

/// Larry's refusal of the estate's `cause`: the part the estate names, never a byte of either
/// file.
fn refused(cause: &AppError) -> ServeError {
    match *cause {
        AppError::Tls { refusal } => ServeError::TlsRefused { refusal },
        // `Tls::from_pem` answers only `Tls`; a future other cause is still a refusal.
        AppError::BadName { .. }
        | AppError::TooMany { .. }
        | AppError::PlanTooLarge { .. }
        | AppError::MalformedPlan { .. }
        | AppError::DuplicateRoute { .. }
        | AppError::MissingCaps { .. }
        | AppError::NoAuthenticator { .. }
        | AppError::BadBudget
        | AppError::BadLimits
        | AppError::Spawn { .. }
        | AppError::ServeIo { .. }
        | AppError::Closed
        | _ => ServeError::TlsRefused {
            refusal: TlsRefusal::Unusable,
        },
    }
}

/// The refusal of `path`'s content.
fn unusable(var: &'static str, path: &Path, reason: &'static str) -> ServeError {
    ServeError::TlsPem {
        var,
        path: path.to_path_buf(),
        reason,
    }
}

/// The bytes of the regular file at `path`, at most [`MAX_PEM_BYTES`].
fn read_pem(var: &'static str, path: &Path) -> Result<Vec<u8>, ServeError> {
    let unreadable = |cause| ServeError::TlsRead {
        var,
        path: path.to_path_buf(),
        cause,
    };
    let file = open_without_blocking(path).map_err(unreadable)?;
    if !file.metadata().map_err(unreadable)?.is_file() {
        return Err(unusable(var, path, "is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(READ_LIMIT)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() > MAX_PEM_BYTES {
        return Err(unusable(var, path, "is larger than 262144 bytes"));
    }
    Ok(bytes)
}

/// `path` opened for reading, returning at once for a FIFO no one writes to.
#[cfg(unix)]
fn open_without_blocking(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(File::from(open(path, flags, Mode::empty())?))
}

/// `path` opened for reading. Off unix there is no FIFO to block on.
#[cfg(not(unix))]
fn open_without_blocking(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::scheme;

    #[test]
    fn a_certificate_announces_https_and_none_announces_http() {
        assert_eq!(
            scheme(&None::<()>),
            "http",
            "a host with no certificate serves plaintext, on loopback only"
        );
        assert_eq!(
            scheme(&Some(())),
            "https",
            "a host with a certificate serves TLS"
        );
    }
}
