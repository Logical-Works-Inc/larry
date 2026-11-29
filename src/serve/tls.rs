//! The certificate and key `larry serve` ends TLS with (larry#505, ADR 0192).
//!
//! Both are read once, at start, from the two paths the settings name. A file must be a regular
//! file of at most [`MAX_PEM_BYTES`], opened without blocking, so a FIFO or a device named by
//! mistake is refused and never read. A link is followed, as certificate renewers publish
//! through links. A refusal names the variable and the path, and never a byte of the file.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::pem::{Error as PemError, PemObject as _};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use super::ServeError;

/// The variable naming the certificate chain's PEM file.
pub(super) const CERT_VAR: &str = "LARRY_SERVE_TLS_CERT";

/// The variable naming the private key's PEM file.
pub(super) const KEY_VAR: &str = "LARRY_SERVE_TLS_KEY";

/// The most bytes read from either file: a long chain is a few tens of kilobytes.
const MAX_PEM_BYTES: usize = 262_144;

/// One byte past [`MAX_PEM_BYTES`], so a larger file is seen as larger.
const READ_LIMIT: u64 = 262_145;

/// The one protocol offered in ALPN: the edge behind the front speaks HTTP/1.1.
const PROTOCOL: &[u8] = b"http/1.1";

/// The server settings from `read`: `None` when neither path is set.
///
/// # Errors
///
/// [`ServeError::TlsHalf`] for one path without the other, [`ServeError::TlsRead`] for a file
/// that cannot be read, [`ServeError::TlsPem`] for one that holds no usable PEM, and
/// [`ServeError::TlsRefused`] for a certificate and key that do not go together.
pub(super) fn load(
    read: &impl Fn(&str) -> Option<String>,
) -> Result<Option<Arc<ServerConfig>>, ServeError> {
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
    let chain = certificates(&cert)?;
    let private = private_key(&key)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(ServeError::TlsRefused)?
        .with_no_client_auth()
        .with_single_cert(chain, private)
        .map_err(ServeError::TlsRefused)?;
    config.alpn_protocols = vec![PROTOCOL.to_vec()];
    Ok(Some(Arc::new(config)))
}

/// Every certificate in `path`'s file, at least one.
fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, ServeError> {
    let bytes = read_pem(CERT_VAR, path)?;
    let chain: Result<Vec<_>, PemError> = CertificateDer::pem_slice_iter(&bytes).collect();
    match chain {
        Ok(chain) if chain.is_empty() => Err(unusable(CERT_VAR, path, "holds no PEM certificate")),
        Ok(chain) => Ok(chain),
        // The PEM error is not carried on: it can quote the file's own bytes.
        Err(_) => Err(unusable(CERT_VAR, path, "is not valid PEM")),
    }
}

/// The first private key in `path`'s file.
fn private_key(path: &Path) -> Result<PrivateKeyDer<'static>, ServeError> {
    let bytes = read_pem(KEY_VAR, path)?;
    match PrivateKeyDer::from_pem_slice(&bytes) {
        Ok(key) => Ok(key),
        Err(PemError::NoItemsFound) => Err(unusable(KEY_VAR, path, "holds no PEM private key")),
        // The PEM error is not carried on: it can quote the key's own bytes.
        Err(_) => Err(unusable(KEY_VAR, path, "is not valid PEM")),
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
