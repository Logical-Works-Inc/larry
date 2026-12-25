//! The certificate and key files `larry serve` is handed, as renewers, editors, mistakes and
//! attackers hand them (larry#505, larry#930, ADR 0192, ADR 0264).
//!
//! Source: CWE-59 (a link is followed only where the contract says so), CWE-400 (a device or a
//! FIFO named by mistake is never read to its end), CWE-209 and CWE-312 (a refusal never
//! carries a byte of either file, and two secrets of one fault class are refused in the same
//! words), and the contract in `serve/tls.rs` (both files are read once, at start, whole, at
//! most 262144 bytes). Requirement proved: material published through links serves; the bound is
//! exact; what cannot be read is one typed line with no secret in it; and a file that changes or
//! vanishes after start touches neither the running host nor a reload.

use std::error::Error;
use std::fs;
use std::path::Path;

use super::ACME_PROBE;
use super::pki::Pki;
use super::tls::{CERT_VAR, KEY_VAR, one_refusal, start_tls, stop_serving};
use super::tls_client::{TlsClient, config};
use crate::os_names::symlink;
use crate::serve_cli::{Serving, fresh_state_dir, issue_key, probe_body};

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The most bytes the host reads of either file.
const MAX_PEM: usize = 262_144;

/// The one line a start over `cert` and `key` is refused with.
fn refused_with(state: &Path, cert: &Path, key: &Path) -> Result<String, Box<dyn Error>> {
    one_refusal(state, &[(CERT_VAR, cert), (KEY_VAR, key)])
}

/// `source` followed by newlines to exactly `total` bytes, written to `target`.
fn padded(source: &Path, target: &Path, total: usize) -> TestResult {
    let mut bytes = fs::read(source)?;
    let more = total
        .checked_sub(bytes.len())
        .ok_or("the material is longer than the bound")?;
    bytes.extend(std::iter::repeat_n(b'\n', more));
    fs::write(target, bytes)?;
    Ok(())
}

/// A request over TLS to `host`, trusting the authority at `authority`, with `key` as its bearer.
fn probe(host: &Serving, authority: &Path, key: &str) -> Result<(u16, String), Box<dyn Error>> {
    let client = config(authority)?;
    let mut session = TlsClient::connect(&client, host.addr())?;
    Ok(session.get(ACME_PROBE, key)?)
}

/// Story: a certificate renewer publishes through a chain of two links and an editor leaves
/// blank lines at the end. The links are followed and the files serve; a file of exactly the
/// bound serves and one byte more is refused naming the bound; files with Windows line ends
/// serve; a link that dangles or loops cannot be read; a device or a directory is not a file.
#[test]
fn sim_renewer_links_the_exact_bound_and_a_device_decide_what_serves() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let pki = Pki::in_dir(&state, "pki")?;
    let published = state.join("published");
    fs::create_dir(&published)?;
    let (inner_cert, inner_key) = (published.join("inner-cert"), published.join("inner-key"));
    let (live_cert, live_key) = (published.join("live-cert"), published.join("live-key"));
    symlink(&pki.cert, &inner_cert)?;
    symlink(&pki.key, &inner_key)?;
    symlink(&inner_cert, &live_cert)?;
    symlink(&inner_key, &live_key)?;

    let mut linked = start_tls("127.0.0.1:0", &state, &live_cert, &live_key)?;
    assert_eq!(
        probe(&linked, &pki.authority, &key)?,
        (200, probe_body()),
        "material published through two links serves"
    );
    stop_serving(&mut linked)?;

    let (full_cert, full_key) = (published.join("full-cert"), published.join("full-key"));
    padded(&pki.cert, &full_cert, MAX_PEM)?;
    padded(&pki.key, &full_key, MAX_PEM)?;
    assert_eq!(fs::metadata(&full_cert)?.len(), u64::try_from(MAX_PEM)?);
    let mut full = start_tls("127.0.0.1:0", &state, &full_cert, &full_key)?;
    assert_eq!(
        probe(&full, &pki.authority, &key)?,
        (200, probe_body()),
        "files of exactly the bound serve"
    );
    stop_serving(&mut full)?;

    let over = published.join("over-cert");
    padded(&pki.cert, &over, MAX_PEM.saturating_add(1))?;
    let line = refused_with(&state, &over, &pki.key)?;
    assert!(
        line.contains("is larger than 262144 bytes") && line.contains(CERT_VAR),
        "one byte past the bound is refused naming the variable and the bound: {line}"
    );
    let over_key = published.join("over-key");
    padded(&pki.key, &over_key, MAX_PEM.saturating_add(1))?;
    let line = refused_with(&state, &pki.cert, &over_key)?;
    assert!(
        line.contains("is larger than 262144 bytes") && line.contains(KEY_VAR),
        "the key has the same bound: {line}"
    );

    let (crlf_cert, crlf_key) = (published.join("crlf-cert"), published.join("crlf-key"));
    fs::write(
        &crlf_cert,
        fs::read_to_string(&pki.cert)?.replace('\n', "\r\n"),
    )?;
    fs::write(
        &crlf_key,
        fs::read_to_string(&pki.key)?.replace('\n', "\r\n"),
    )?;
    let mut crlf = start_tls("127.0.0.1:0", &state, &crlf_cert, &crlf_key)?;
    assert_eq!(
        probe(&crlf, &pki.authority, &key)?,
        (200, probe_body()),
        "material saved with Windows line ends serves"
    );
    stop_serving(&mut crlf)?;

    let (loop_a, loop_b) = (published.join("loop-a"), published.join("loop-b"));
    symlink(&loop_b, &loop_a)?;
    symlink(&loop_a, &loop_b)?;
    let dangling = published.join("dangling");
    symlink(published.join("gone"), &dangling)?;
    for (name, cert) in [("a loop", &loop_a), ("a dangling link", &dangling)] {
        let line = refused_with(&state, cert, &pki.key)?;
        assert!(
            line.contains(CERT_VAR) && line.contains("cannot be read"),
            "{name} cannot be read: {line}"
        );
    }
    // Windows has no path to a device that opens as these do.
    let devices: &[&str] = if cfg!(unix) {
        &["/dev/zero", "/dev/null"]
    } else {
        &[]
    };
    for &device in devices {
        let line = refused_with(&state, &pki.cert, Path::new(device))?;
        assert!(
            line.contains(KEY_VAR) && line.contains("is not a regular file"),
            "{device} named as the key is refused and never read: {line}"
        );
    }
    let aimed_at_a_directory = published.join("to-a-directory");
    symlink(&published, &aimed_at_a_directory)?;
    let line = refused_with(&state, &aimed_at_a_directory, &pki.key)?;
    // A directory opens for nobody on Windows.
    let why = if cfg!(windows) {
        "cannot be read"
    } else {
        "is not a regular file"
    };
    assert!(
        line.contains(why),
        "a link to a directory is not a regular file: {line}"
    );
    Ok(())
}

/// Story: two different private keys that do not belong to the certificate are refused one after
/// the other under one file name, and so are two keys damaged the same way. An outsider who reads
/// the refusals learns the class of the fault and no byte of either secret: the words for the
/// second are the words for the first, and neither carries a line of any file.
#[test]
fn sim_two_secrets_of_one_fault_class_are_refused_in_the_same_words() -> TestResult {
    let state = fresh_state_dir()?;
    let good = Pki::in_dir(&state, "good")?;
    let first = Pki::in_dir(&state, "first")?;
    let second = Pki::in_dir(&state, "second")?;
    let planted = state.join("planted.pem");
    let mut mismatched = Vec::new();
    let mut secrets: Vec<String> = Vec::new();
    for other in [&first, &second] {
        for file in [&other.key, &other.cert, &good.key, &good.cert] {
            secrets.extend(fs::read_to_string(file)?.lines().map(String::from));
        }
        fs::copy(&other.key, &planted)?;
        mismatched.push(refused_with(&state, &good.cert, &planted)?);
    }
    let (one, other) = (
        mismatched.first().ok_or("a line")?,
        mismatched.get(1).ok_or("a line")?,
    );
    assert_eq!(
        one, other,
        "a key that does not belong is refused alike, whoever's it is"
    );
    assert!(
        one.contains("certificate and key are refused"),
        "the class is named: {one}"
    );

    let mut torn = Vec::new();
    for body in ["!!torn!!", "?? another body that is not base64 ??"] {
        let secret = fs::read_to_string(&good.key)?;
        let (head, tail) = secret
            .lines()
            .next()
            .zip(secret.lines().last())
            .ok_or("the key has its armour lines")?;
        fs::write(&planted, format!("{head}\n{body}\n{tail}\n"))?;
        torn.push(refused_with(&state, &good.cert, &planted)?);
    }
    let (one, other) = (torn.first().ok_or("a line")?, torn.get(1).ok_or("a line")?);
    assert_eq!(
        one, other,
        "two bodies of one damage are refused in one voice"
    );
    assert!(
        one.contains("the private key is not well-formed"),
        "the class is named: {one}"
    );
    for line in mismatched.iter().chain(&torn) {
        for secret in secrets
            .iter()
            .filter(|part| !part.starts_with("-----") && part.len() > 8)
        {
            assert!(
                !line.contains(secret.as_str()),
                "a line of a file is printed: {line}"
            );
        }
    }
    Ok(())
}

/// Story: the host is up and its renewer then overwrites both files with rubbish, and later
/// deletes them. Both are read once, at start, so a new client still handshakes with the
/// certificate the host started with, a reload of the key store (SIGHUP) neither reads them nor
/// stops serving, the stop is clean, and a restart then is refused by name.
#[test]
fn sim_files_that_change_or_vanish_after_start_touch_neither_the_host_nor_a_reload() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let pki = Pki::in_dir(&state, "pki")?;
    let live = state.join("live");
    fs::create_dir(&live)?;
    let (cert, private) = (live.join("fullchain.pem"), live.join("privkey.pem"));
    fs::copy(&pki.cert, &cert)?;
    fs::copy(&pki.key, &private)?;
    let mut host = start_tls("127.0.0.1:0", &state, &cert, &private)?;
    assert_eq!(
        probe(&host, &pki.authority, &key)?,
        (200, probe_body()),
        "before"
    );

    fs::write(&cert, b"renewal in progress\n")?;
    fs::write(&private, b"")?;
    assert_eq!(
        probe(&host, &pki.authority, &key)?,
        (200, probe_body()),
        "rubbish where the files were changes nothing for a new client"
    );
    fs::remove_file(&cert)?;
    fs::remove_file(&private)?;
    host.read_again(&state)?;
    let ack = host.next_line()?;
    assert!(
        ack.contains("reloaded"),
        "the reload acknowledges and does not read the files: {ack}"
    );
    assert_eq!(
        probe(&host, &pki.authority, &key)?,
        (200, probe_body()),
        "after a reload with the files gone the host still serves its certificate"
    );
    stop_serving(&mut host)?;

    let line = refused_with(&state, &cert, &private)?;
    assert!(
        line.contains(CERT_VAR) && line.contains("cannot be read"),
        "a restart with the files gone says which and why: {line}"
    );
    Ok(())
}
