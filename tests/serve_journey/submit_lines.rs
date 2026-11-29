//! A module of `serve_journey::events`: the one line and the counts each task submit
//! leaves (larry#835, larry#504), read with the line helpers of its parent.
//!
//! Source: the OWASP Logging Cheat Sheet (one record for each request, never the
//! credential) and the traffic signal of Site Reliability Engineering chapter 6.
//! Requirement proved: an operator reads one line for each submit with the status its
//! client got, and the tenant counts it under its route.

use lgwks_std::json::{Value, json};

use super::super::serve_cli::{exchange, fresh_state_dir, issue_key};
use super::super::{TestResult, start_on};
use super::{answered, metrics_body, read_streams};

#[test]
fn a_submitted_task_is_one_line_and_one_count_under_its_route() -> TestResult {
    let state = fresh_state_dir()?;
    let acme = issue_key(&state, "acme")?;
    let mut serving = start_on(&state)?;
    let addr = serving.addr();
    let mut bodies = Vec::with_capacity(3);
    // The door refuses the first, the edge refuses the second before the door.
    for (method, path, sent, key) in [
        ("POST", "/t/acme/tasks", "{}", Some(&acme)),
        ("POST", "/t/acme/tasks", "{", Some(&acme)),
        ("GET", "/nowhere", "", None),
    ] {
        let key = key.map(String::as_str);
        let (got, body) = exchange(addr, method, path, sent.as_bytes(), key)?;
        assert_eq!(got, 400, "{method} {path}: {body}");
        bodies.push(body);
    }
    let [refused_by_door, refused_by_edge, nameless] =
        <[String; 3]>::try_from(bodies).map_err(|got| format!("three answers: {got:?}"))?;
    let (said, heard) = read_streams(&mut serving, 3)?;
    assert_eq!(said, Vec::<Value>::new(), "a submit has no second line");
    assert_eq!(
        heard,
        vec![
            answered("POST", "/tasks", 400, Some("acme"), &refused_by_door),
            answered("POST", "/tasks", 400, Some("acme"), &refused_by_edge),
            answered("GET", "unmatched", 400, None, &nameless),
        ],
        "each submit is one line with the status its client got"
    );
    let own = metrics_body(addr, "acme", &acme)?;
    assert_eq!(
        own.get("requests_total"),
        Some(&json!({ "/tasks": { "400": 2 } })),
        "both submits are counted under their route: {own}"
    );
    assert_eq!(
        own.get("served_total")
            .and_then(|answers| answers.get("/tasks")),
        Some(&json!(1)),
        "the door counts the submit it answered: {own}"
    );
    Ok(())
}
