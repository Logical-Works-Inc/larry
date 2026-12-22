//! A stored route that points inside the host's own network (larry#627), driven through the
//! shipped `larry mcp`. Source: CWE-918 (server-side request forgery), RFC 3927 (169.254/16,
//! where cloud metadata answers) and the OWASP SSRF Prevention Cheat Sheet. Requirement
//! proved: a remote door refuses such a route typed, seals nothing and opens no connection.

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::Path;

use lgwks_larry::executor::routes;

use super::mcp_task::{briefed, submit};
use crate::json_at::At;
use crate::mcp_support::{Session, TestResult};
use crate::route_key::key_env;

/// Stores `url` as the default route of `state`'s tenant and names its key variable.
fn add_default_route(state: &Path, url: &str) -> TestResult<String> {
    let variable = key_env(state, "INWARD")?;
    let directory = state.to_string_lossy().into_owned();
    let mut out = Vec::new();
    routes::run(
        |name| (name == "LARRY_STATE_DIR").then(|| directory.clone()),
        &[
            "add",
            "inward",
            "--url",
            url,
            "--model",
            "model-a",
            "--key-env",
            &variable,
            "--residency",
            "CA",
            "--default",
        ],
        &mut out,
    )?;
    Ok(variable)
}

/// A non-blocking listener on loopback that nothing may ever reach, with its port.
fn untouched() -> TestResult<(TcpListener, u16)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

/// Whether no connection ever reached `listener`.
fn no_connection(listener: &TcpListener) -> bool {
    matches!(listener.accept(), Err(ref cause) if cause.kind() == ErrorKind::WouldBlock)
}

/// The literal and local hosts the written name already gives away (larry#627), then the
/// public-looking names whose answers point inward (larry#510). The answers are injected
/// through `LARRY_MODEL_RESOLVE`, never `/etc/hosts`, and a proxy is set throughout: a
/// proxy would resolve the name itself, so a checked call never takes one.
#[test]
fn a_route_to_the_metadata_address_is_refused() -> TestResult<()> {
    let (listener, port) = untouched()?;
    let (proxy, proxy_port) = untouched()?;
    let proxy_url = OsString::from(format!("http://127.0.0.1:{proxy_port}"));
    let written = "private or local destination";
    let answered = "route host gateway.example resolves to an address that is not public";
    let local = format!("https://gateway.example:{port}/v1");
    for (url, answers, reason) in [
        (format!("https://localhost:{port}/v1"), "", written),
        (String::from("https://169.254.169.254/v1"), "", written),
        (String::from("https://vault.internal/v1"), "", written),
        (
            String::from("https://gateway.example/v1"),
            "gateway.example=169.254.169.254",
            answered,
        ),
        (local.clone(), "gateway.example=127.0.0.1", answered),
        (
            local,
            "gateway.example=1.1.1.1,gateway.example=127.0.0.1",
            answered,
        ),
    ] {
        let (state, origin) = crate::origin::fixture()?;
        let variable = add_default_route(state.path(), &url)?;
        let key = OsString::from("route-key");
        let table = OsString::from(answers);
        let env: [(&str, &OsStr); 4] = [
            ("LARRY_STATE_DIR", state.path().as_os_str()),
            (variable.as_str(), key.as_os_str()),
            ("LARRY_MODEL_RESOLVE", table.as_os_str()),
            ("HTTPS_PROXY", proxy_url.as_os_str()),
        ];
        let mut session = Session::start_with(&env)?;
        session.initialize()?;
        let result = submit(
            &mut session,
            &briefed(origin.path(), &["README"], &["true"]),
        )?;
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        assert!(
            result.at("/structuredContent")?.get("report").is_none(),
            "{url} {answers}: a refusal seals nothing: {result}"
        );
        let (code, message) = super::failure_of(&result)?;
        assert!(
            code == "task_refused" && message.contains(reason),
            "{url} {answers}: {code}: {message}"
        );
        assert!(
            reason == written || !(message.contains("127.0.0.1") || message.contains("169.254")),
            "{url} {answers}: a remote caller is not told the inward answer: {message}"
        );
    }
    assert!(
        no_connection(&listener),
        "no connection was opened to the local listener"
    );
    assert!(no_connection(&proxy), "no connection was opened to a proxy");
    Ok(())
}
