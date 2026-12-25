//! A module of `serve_journey`: what the edge of `larry serve` answers a request its route cannot
//! take (larry#1068): the wrong type, the wrong verb, `HEAD`, and a body that breaks off.
//!
//! Source: RFC 9110 sections 9.3.2 (`HEAD`), 10.2.1 (`Allow`), 15.5.1 (400), 15.5.6 (405) and 15.5.16
//! (415), and CWE-352: a web page can post `text/plain` to another site with no preflight.
//! Requirement proved: such a post never reaches a door, however good its key, and each refusal
//! tells the client what to change.

use std::error::Error;
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::Duration;

use lgwks_std::json::{self, Value, json};

use super::serve_cli::{fresh_state_dir, get, issue_key};
use super::{TestResult, start_on};

/// How long one exchange may take: a bound on a hung host, never a pace.
const TIMEOUT: Duration = Duration::from_secs(20);

/// A task submit the door would read, were it declared JSON.
const SUBMIT: &str = r#"{"protocol":{},"task":{}}"#;

/// Sends `head` lines and `body` for `method path`, declaring `length` bytes, then ends the
/// sending side; the answer's status, its lowercase head and its body.
fn send(
    addr: SocketAddr,
    line: &str,
    headers: &str,
    (body, length): (&str, usize),
) -> Result<(u16, String, String), Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let request = format!(
        "{line} HTTP/1.1\r\nhost: {addr}\r\n{headers}content-length: {length}\r\nconnection: close\r\n\r\n{body}"
    );
    stream.write_all(request.as_bytes())?;
    if body.len() < length {
        stream.shutdown(Shutdown::Write)?;
    }
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    let (head, said) = answer.split_once("\r\n\r\n").ok_or("no end of head")?;
    let status = head.get(9..12).ok_or("no status")?.parse()?;
    Ok((status, head.to_ascii_lowercase(), String::from(said)))
}

/// `tenant`'s bearer line.
fn bearer(key: &str) -> String {
    format!("authorization: Bearer {key}\r\n")
}

/// A body not declared JSON is refused at the edge with no run and no store row, whatever its
/// key; the same body declared JSON reaches the door.
#[test]
fn a_body_not_declared_json_is_415_and_reaches_no_door() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let serving = start_on(&state)?;
    let addr = serving.addr();
    let whole = (SUBMIT, SUBMIT.len());
    for path in ["/tasks", "/tasks/cancel", "/receipts", "/receipts/read"] {
        let line = format!("POST /t/acme{path}");
        for declared in [
            "",
            "content-type: text/plain\r\n",
            "content-type: application/x-www-form-urlencoded\r\n",
            "content-type: multipart/form-data; boundary=x\r\n",
            "content-type: application/jsonp\r\n",
        ] {
            let sent = send(addr, &line, &format!("{}{declared}", bearer(&key)), whole)?;
            assert_eq!(
                (sent.0, sent.2.as_str()),
                (415, "send this body as application/json"),
                "{line} {declared:?}"
            );
        }
    }
    for declared in ["application/json", "Application/JSON; charset=utf-8"] {
        let headers = format!("{}content-type: {declared}\r\n", bearer(&key));
        let (status, _, said) = send(addr, "POST /t/acme/tasks", &headers, whole)?;
        assert_eq!(status, 400, "{declared}: {said}");
        let said: Value = json::from_str(&said)?;
        assert_eq!(
            said.get("error"),
            Some(&json!("bad_request")),
            "Larry's own refusal"
        );
    }
    let (_, metrics) = get(addr, "/t/acme/metrics", Some(&key))?;
    let counted: Value = json::from_str(&metrics)?;
    assert_eq!(
        counted
            .get("served_total")
            .and_then(|routes| routes.get("/tasks")),
        Some(&json!(2)),
        "only the two declared bodies reached the door: {counted}"
    );
    Ok(())
}

/// A known path answers another verb 405 and names its own; an unknown path is 404 whatever the
/// verb. Both were 404 for a GET or a POST before.
#[test]
fn a_verb_a_route_does_not_take_is_405_and_names_those_it_does() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let serving = start_on(&state)?;
    let addr = serving.addr();
    for (line, status, allow) in [
        ("GET /t/acme/tasks", 405, Some("allow: post")),
        ("HEAD /t/acme/tasks", 405, Some("allow: post")),
        ("POST /t/acme/whoami", 405, Some("allow: get,head")),
        ("DELETE /t/acme/receipts", 405, Some("allow: get,head,post")),
        ("GET /t/acme/nowhere", 404, None),
        ("DELETE /t/acme/nowhere", 404, None),
    ] {
        let (got, head, said) = send(addr, line, &bearer(&key), ("", 0))?;
        assert_eq!(got, status, "{line}: {said}");
        let named = head
            .split("\r\n")
            .find(|header| header.starts_with("allow:"));
        assert_eq!(named, allow, "{line}");
    }
    let (stranger, head, _) = send(addr, "GET /t/acme/tasks", "", ("", 0))?;
    assert_eq!(stranger, 401, "a stranger learns no verb");
    assert!(!head.contains("allow:"), "{head}");
    Ok(())
}

/// `HEAD` is the `GET` answer's status and length with no body, behind the same key.
#[test]
fn head_answers_as_get_does_with_no_body() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let serving = start_on(&state)?;
    let addr = serving.addr();
    for path in ["/healthz", "/whoami", "/receipts"] {
        let read = send(addr, &format!("GET /t/acme{path}"), &bearer(&key), ("", 0))?;
        let head = send(addr, &format!("HEAD /t/acme{path}"), &bearer(&key), ("", 0))?;
        assert_eq!((head.0, head.2.as_str()), (200, ""), "{path}");
        let length = format!("content-length: {}", read.2.len());
        assert!(head.1.contains(&length), "{path}: {length} in {}", head.1);
    }
    let stranger = send(addr, "HEAD /t/acme/whoami", "", ("", 0))?;
    assert_eq!(stranger.0, 401, "HEAD needs the key too");
    Ok(())
}

/// A body that ends before its declared length is the client's 400, where it was a 413 that
/// told the client to send less.
#[test]
fn a_body_that_breaks_off_is_400() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let serving = start_on(&state)?;
    let headers = format!("{}content-type: application/json\r\n", bearer(&key));
    for cut in [1, SUBMIT.len().div_ceil(2), SUBMIT.len().saturating_sub(1)] {
        let part = SUBMIT.get(..cut).ok_or("a cut")?;
        let (status, _, said) = send(
            serving.addr(),
            "POST /t/acme/tasks",
            &headers,
            (part, SUBMIT.len()),
        )?;
        assert_eq!(
            (status, said.as_str()),
            (400, "the body could not be read"),
            "cut at {cut}"
        );
    }
    Ok(())
}
