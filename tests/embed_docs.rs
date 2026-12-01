//! The embedding guide cannot drift from the door it documents (larry#889, ADR 0241). The
//! events are read from the shipped `larry run` source, not from a list kept here, so a new
//! event the guide does not name fails this test.
//! Source: SD-7 (no doc claims what the code does not do) and JSON Lines (one value per line).

use std::error::Error;
use std::fs;
use std::path::Path;

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The `"event": "<name>"` names `run_cli.rs` prints, in order of first use.
fn printed_events(source: &str) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for piece in source.split("\"event\": \"").skip(1) {
        if let Some((name, _)) = piece.split_once('"')
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

/// Every event `larry run` prints is named in the guide's protocol table, with the answer
/// rule, the exit rule and the stop names beside it; the README sends a reader there.
#[test]
fn the_embedding_guide_names_every_event_and_answer() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(root.join("src/bin/larry/run_cli.rs"))?;
    let guide = fs::read_to_string(root.join("docs/embedding.md"))?;
    let events = printed_events(&source);
    assert!(events.len() >= 7, "the door prints its events: {events:?}");
    let missing: Vec<&&str> = events
        .iter()
        .filter(|name| !guide.contains(&format!("| `{name}` |")))
        .collect();
    assert!(missing.is_empty(), "the guide's table misses {missing:?}");
    for must in [
        "`y` or `yes`",
        "end of input",
        "`end_turn`",
        "`max_turn_requests`",
        "`refusal`",
        "`cancelled`",
        "exit 0",
        "Host",
        "embed::run",
    ] {
        assert!(guide.contains(must), "the guide says {must}");
    }
    let readme = fs::read_to_string(root.join("README.md"))?;
    assert!(
        readme.contains("/docs/embedding.md"),
        "the README links the guide"
    );
    Ok(())
}

/// The reader finds each name once, in order, and a source with no event prints none.
#[test]
fn printed_events_reads_each_name_once_in_order() {
    let source = r#"json!({"event": "a"}); json!({"event": "b"}); json!({"event": "a"})"#;
    assert_eq!(printed_events(source), ["a", "b"]);
    assert!(printed_events("no events here").is_empty());
}
