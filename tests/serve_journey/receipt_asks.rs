//! A module of `serve_journey`: what a receipt ask of the shipped `larry serve` is answered and
//! said to be when no receipt is there (larry#836), apart from the journeys that first run a task,
//! so that it runs on every system (larry#1091).
//!
//! Source: RFC 9110 sections 15.5.1 (400), 15.5.2 (401) and 15.5.5 (404), and the OWASP Logging
//! Cheat Sheet (one record for each request). Requirement proved: an ask the door cannot read is
//! refused with its type, and each ask is one line and one count with the status its client got.

use lgwks_std::json::{self, Value, json};

use super::serve_cli::{exchange, fresh_state_dir, get, issue_key};
use super::{TestResult, start_on, text_of};

/// The receipt list of `tenant`.
pub(super) fn receipts_of(tenant: &str) -> String {
    format!("/t/{tenant}/receipts")
}

/// The receipt read of `tenant`.
pub(super) fn read_of(tenant: &str) -> String {
    format!("/t/{tenant}/receipts/read")
}

#[test]
fn a_receipt_request_the_door_cannot_read_is_refused_typed() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let serving = start_on(&state)?;
    let addr = serving.addr();
    let cases: [(String, &str); 9] = [
        // A client that forgot to wrap its cursor, and one that sent a list.
        (receipts_of("acme"), r#""7.id""#),
        (receipts_of("acme"), r#"["7.id"]"#),
        (receipts_of("acme"), r#"{"after": 7}"#),
        (receipts_of("acme"), r#"{"after": ""}"#),
        (receipts_of("acme"), r#"{"after": "no-dot"}"#),
        (receipts_of("acme"), r#"{"after": "soon.id"}"#),
        (read_of("acme"), "{}"),
        (read_of("acme"), r#"{"task_id": 7}"#),
        (read_of("acme"), "null"),
    ];
    for (path, body) in cases {
        let (status, answer) = exchange(addr, "POST", &path, body.as_bytes(), Some(&key))?;
        assert_eq!(
            (status, text_of(&answer, "error")?),
            (400, String::from("bad_request")),
            "{path} {body}: {answer}"
        );
    }
    let (status, answer) = get(addr, &receipts_of("acme"), None)?;
    assert_eq!(status, 401, "no key, no list: {answer}");
    Ok(())
}

#[test]
fn a_receipt_ask_is_one_line_with_the_status_its_client_got() -> TestResult {
    let state = fresh_state_dir()?;
    let key = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let (list_path, read_path) = (receipts_of("acme"), read_of("acme"));
    let asks = [
        ("GET", &list_path, "", "/receipts", 200),
        (
            "POST",
            &read_path,
            r#"{"task_id":"x"}"#,
            "/receipts/read",
            404,
        ),
        ("POST", &read_path, "{}", "/receipts/read", 400),
    ];
    let mut owed = Vec::with_capacity(asks.len());
    for (method, path, body, route, status) in asks {
        let (got, answer) = exchange(addr, method, path, body.as_bytes(), Some(&key))?;
        assert_eq!(got, status, "{method} {path}: {answer}");
        owed.push(json!({
            "event": "answered", "method": method, "route": route,
            "status": status, "tenant": "acme", "bytes": answer.len(),
        }));
    }
    for wanted in owed {
        let mut said: Value = json::from_str(&serving.next_raw_line()?)?;
        let took = said
            .as_object_mut()
            .and_then(|all| all.remove("elapsed_us"));
        assert_eq!(said, wanted, "one line, with the status the client got");
        assert!(took.is_some(), "the line says what the answer took: {said}");
    }
    let (_, metrics) = get(addr, "/t/acme/metrics", Some(&key))?;
    let counted: Value = json::from_str(&metrics)?;
    assert_eq!(
        counted.get("requests_total"),
        Some(&json!({ "/receipts": { "200": 1 }, "/receipts/read": { "400": 1, "404": 1 } })),
        "each ask is counted under its route with its status: {metrics}"
    );
    Ok(())
}
