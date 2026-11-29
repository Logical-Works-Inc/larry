//! `larry mcp add|list|remove` (larry#685, larry#726): the MCP servers a person added, kept by
//! the shipped binary. Source: Model Context Protocol 2025-11-25, stdio transport (a client
//! starts the server as a subprocess); CWE-427 (an uncontrolled search path).
//! Requirement: only a command the person wrote is kept, one name is one server, and what
//! would run a file nobody named is refused in one line.

use std::process::Output;

use super::*;

/// One shipped `larry` command under `state`, with nothing else in its environment.
fn larry(state: &Path, words: &[&str]) -> Journey<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .args(words)
        .env_clear()
        .env("LARRY_STATE_DIR", state);
    coverage::forward(&mut command);
    Ok(command.output()?)
}

/// `larry mcp add name argv...` under `state`, which must succeed.
fn add(state: &Path, name: &str, argv: &[&str]) -> Journey {
    let mut words = vec!["mcp", "add", name];
    words.extend_from_slice(argv);
    let added = larry(state, &words)?;
    assert!(
        added.status.success(),
        "{words:?}: {}",
        String::from_utf8_lossy(&added.stderr)
    );
    Ok(())
}

/// `larry mcp add`, `list` and `remove` keep what a person asked for and refuse what would run
/// something they did not name: a relative path would pick a file from whatever folder Larry
/// happened to start in (CWE-427).
#[test]
fn cli_journey_mcp_servers_are_added_listed_and_removed() -> Journey {
    let (state, _work) = fixture()?;
    let listed = || -> Journey<String> {
        let list = larry(state.path(), &["mcp", "list"])?;
        assert!(list.status.success(), "list exits 0");
        Ok(String::from_utf8(list.stdout)?)
    };
    assert!(
        listed()?.contains("no MCP servers"),
        "an empty list says so"
    );
    add(state.path(), "files", &["/bin/sh", "-c", "exit 0"])?;
    for (words, why) in [
        (&["mcp", "add", "files", "/bin/sh"][..], "a name in use"),
        (&["mcp", "add", "Bad Name", "/bin/sh"][..], "a bad name"),
        (&["mcp", "add", "near", "./server"][..], "a relative path"),
        (&["mcp", "add", "none"][..], "no program"),
        (&["mcp", "remove", "absent"][..], "an absent name"),
    ] {
        let refused = larry(state.path(), words)?;
        let said = String::from_utf8(refused.stderr)?;
        assert_eq!(refused.status.code(), Some(1), "{why}: {said}");
        assert_eq!(said.lines().count(), 1, "{why} is one line: {said}");
    }
    let held = listed()?;
    assert_eq!(held.lines().count(), 1, "only the one added: {held}");
    assert!(held.contains("files") && held.contains("/bin/sh"), "{held}");
    let removed = larry(state.path(), &["mcp", "remove", "files"])?;
    assert!(removed.status.success(), "remove exits 0");
    assert!(listed()?.contains("no MCP servers"), "it is gone");
    Ok(())
}
