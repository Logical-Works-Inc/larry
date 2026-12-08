//! A TLS client for the shipped `larry serve` (larry#505): rustls over a blocking socket, the
//! test authority its one root, session resumption off so every connection is a full handshake,
//! and HTTP/1.1 with the connection kept open between requests.

use std::io::{self, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

// The estate's TLS client types, the ones the app edge's `tls` feature compiles (larry#930):
// Larry holds no direct `rustls` edge, so the storefront re-export stands in for it.
use lgwks_deps::tokio_rustls::rustls;
use rustls::client::Resumption;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// A bound on a hung host, never the pace of a working one.
const TIMEOUT: Duration = Duration::from_secs(20);

/// Client settings trusting `authority` and nothing else.
pub(crate) fn config(authority: &Path) -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    let certificate = CertificateDer::from_pem_file(authority).map_err(io::Error::other)?;
    roots.add(certificate).map_err(io::Error::other)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config.resumption = Resumption::disabled();
    Ok(Arc::new(config))
}

/// One TLS connection to the host.
pub(crate) struct TlsClient {
    /// The session and its socket.
    stream: StreamOwned<ClientConnection, TcpStream>,
}

impl TlsClient {
    /// A connection to `addr`, naming `localhost`; the handshake runs with the first bytes.
    pub(crate) fn connect(config: &Arc<ClientConfig>, addr: SocketAddr) -> io::Result<Self> {
        let socket = TcpStream::connect(addr)?;
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
        socket.set_nodelay(true)?;
        let name = ServerName::try_from("localhost").map_err(io::Error::other)?;
        let session = ClientConnection::new(Arc::clone(config), name).map_err(io::Error::other)?;
        Ok(Self {
            stream: StreamOwned::new(session, socket),
        })
    }

    /// Runs the handshake to its end.
    pub(crate) fn shake(&mut self) -> io::Result<()> {
        while self.stream.conn.is_handshaking() {
            self.stream.conn.complete_io(&mut self.stream.sock)?;
        }
        Ok(())
    }

    /// `GET path` as `key` on this connection: the status and the body.
    pub(crate) fn get(&mut self, path: &str, key: &str) -> io::Result<(u16, String)> {
        let request = format!(
            "GET {path} HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer {key}\r\n\r\n"
        );
        self.stream.write_all(request.as_bytes())?;
        self.stream.flush()?;
        let mut answer = Vec::new();
        loop {
            if let Some(read) = response(&answer)? {
                return Ok(read);
            }
            let mut chunk = [0; 1024];
            let count = self.stream.read(&mut chunk)?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            answer.extend(chunk.iter().take(count));
        }
    }

    /// Ends this side of the session with `close_notify`.
    pub(crate) fn close(&mut self) -> io::Result<()> {
        self.stream.conn.send_close_notify();
        self.stream.flush()
    }

    /// Reads until the host ends the session: the bytes read, and an error when the socket
    /// closed with no `close_notify`.
    pub(crate) fn until_closed(&mut self) -> io::Result<usize> {
        let mut rest = Vec::new();
        self.stream.read_to_end(&mut rest)
    }

    /// Closes the sending half of the socket, with no `close_notify`.
    pub(crate) fn stop_sending(&self) -> io::Result<()> {
        self.stream.sock.shutdown(Shutdown::Write)
    }
}

/// The status and body of `answer`, once all of it arrived.
fn response(answer: &[u8]) -> io::Result<Option<(u16, String)>> {
    let text = std::str::from_utf8(answer).map_err(io::Error::other)?;
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return Ok(None);
    };
    let status = head
        .strip_prefix("HTTP/1.1 ")
        .and_then(|rest| rest.get(..3))
        .ok_or_else(|| io::Error::other(format!("no status line: {head}")))?
        .parse()
        .map_err(io::Error::other)?;
    let length: usize = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|pair| pair.0.eq_ignore_ascii_case("content-length"))
        .ok_or_else(|| io::Error::other(format!("no content-length: {head}")))?
        .1
        .trim()
        .parse()
        .map_err(io::Error::other)?;
    Ok((body.len() >= length).then(|| (status, String::from(body))))
}
