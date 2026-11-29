//! A throwaway certificate authority and one server certificate, made by the host's `openssl`
//! in a test's own directory (larry#505), so no private key is ever committed. The certificate
//! names `127.0.0.1` and `localhost` and nothing else.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The `openssl` settings: an authority that may sign, and a server certificate that may not.
const SETTINGS: &str = "[req]
distinguished_name = name
prompt = no
[name]
CN = larry test
[authority]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
[server]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
subjectAltName = IP:127.0.0.1, DNS:localhost
authorityKeyIdentifier = keyid
";

/// The files of one authority and its server certificate.
pub(crate) struct Pki {
    /// The authority's certificate, what a client trusts.
    pub(crate) authority: PathBuf,
    /// The server's certificate chain.
    pub(crate) cert: PathBuf,
    /// The server's private key.
    pub(crate) key: PathBuf,
}

/// Runs `openssl` in `dir`, failing with what it said.
fn openssl(dir: &Path, args: &[&str]) -> io::Result<()> {
    let output = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "openssl {args:?}: {}, {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    )))
}

impl Pki {
    /// A fresh authority and server certificate under `dir/name`, ECDSA P-256.
    pub(crate) fn in_dir(dir: &Path, name: &str) -> io::Result<Self> {
        let home = dir.join(name);
        std::fs::create_dir_all(&home)?;
        std::fs::write(home.join("openssl.cnf"), SETTINGS)?;
        let fresh = [
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-config",
            "openssl.cnf",
        ];
        let mut authority = vec!["req", "-x509", "-days", "2", "-extensions", "authority"];
        authority.extend(fresh);
        authority.extend([
            "-subj",
            "/CN=larry test authority",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
        ]);
        openssl(&home, &authority)?;
        let mut request = vec!["req"];
        request.extend(fresh);
        request.extend([
            "-subj",
            "/CN=localhost",
            "-keyout",
            "server.key",
            "-out",
            "server.csr",
        ]);
        openssl(&home, &request)?;
        let signed = [
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "2",
            "-extfile",
            "openssl.cnf",
            "-extensions",
            "server",
            "-out",
            "server.pem",
        ];
        openssl(&home, &signed)?;
        Ok(Self {
            authority: home.join("ca.pem"),
            cert: home.join("server.pem"),
            key: home.join("server.key"),
        })
    }
}
