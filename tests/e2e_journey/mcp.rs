//! `larry mcp add|list|remove` (larry#685, larry#726): the MCP servers a person added, kept by
//! the shipped binary. Source: Model Context Protocol 2025-11-25, stdio transport (a client
//! starts the server as a subprocess); CWE-427 (an uncontrolled search path).
//! Requirement: only a command the person wrote is kept, one name is one server, and what
//! would run a file nobody named is refused in one line.

use std::process::Output;

use super::*;

use crate::journal_key;

/// One shipped `larry` command under `state`, with nothing else in its
/// environment. The child names the journal key file beside the state
/// directory (larry#913).
fn larry(state: &Path, words: &[&str]) -> Journey<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .args(words)
        .env_clear()
        .env("LARRY_STATE_DIR", state);
    journal_key::keyed_command(&mut command, &[("LARRY_STATE_DIR", state.as_os_str())])?;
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

/// A server of the operator's own: reads `initialize`, answers it, reads the notification and
/// `tools/list`, answers with two tools and stays up until its input ends.
const NOTES_SERVER: &str = r#"read -r a
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"notes","version":"v"}}}'
read -r b
read -r c
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"find_note","inputSchema":{"type":"object"}},{"name":"save_note","inputSchema":{"type":"object"}}]}}'
cat >/dev/null"#;

/// `/mcp` lists each stored server with its tools, and a server that never answers is listed
/// as down within its bound while the frame keeps taking keys; nothing it started is left.
/// Source: MCP 2025-11-25, Lifecycle: a client SHOULD bound every request with a timeout, and
/// stdio shutdown ends the server process (larry#685).
#[test]
fn tui_journey_mcp_lists_healthy_servers_and_marks_the_hung_one_down() -> Journey {
    let (state, work) = fixture()?;
    let pid_file = state.path().join("stuck.pid");
    let pid_path = pid_file.to_str().ok_or("the state path is not text")?;
    add(state.path(), "built", &[env!("CARGO_BIN_EXE_larry"), "mcp"])?;
    add(state.path(), "notes", &["/bin/sh", "-c", NOTES_SERVER])?;
    // Never answers and ignores the end of its input, so only a kill ends it.
    add(
        state.path(),
        "stuck",
        &[
            "/bin/sh",
            "-c",
            "echo $$ > \"$0\"; exec sleep 300",
            pid_path,
        ],
    )?;
    let ran = frame_in(
        &state,
        work,
        Config::seeded(11),
        Box::new(|pty, mock, _| {
            pty.wait_for(READY)?;
            let asked = Instant::now();
            pty.send("/mcp\r")?;
            pty.wait_for("Listing MCP servers")?;
            // The hung server is still inside its bound: keys are answered meanwhile.
            pty.send("typed meanwhile")?;
            pty.wait_for("typed meanwhile")?;
            // A frame that waited on the listing would paint the keys only with its rows.
            assert!(
                !pty.screen_text().contains("stuck: down"),
                "the keys were answered before the hung server's bound passed"
            );
            pty.wait_until("stuck listed as down", |screen| {
                screen.contains("stuck: down")
            })?;
            // MEASURED, never a pass condition: the whole listing with one server hung.
            let took = asked.elapsed().as_millis();
            writeln!(std::io::stdout().lock(), "mcp_listing_one_hung_ms={took}")?;
            pty.wait_until("both healthy servers listed with their tools", |screen| {
                ["larry_submit_task", "find_note", "save_note"]
                    .iter()
                    .all(|tool| screen.contains(tool))
            })?;
            let stuck = std::fs::read_to_string(&pid_file)?.trim().to_owned();
            let alive = Command::new("kill")
                .args(["-0", &stuck])
                .stderr(Stdio::null())
                .status()?;
            assert!(!alive.success(), "the hung server {stuck} was killed");
            assert_eq!(mock.served(), 0, "listing asks the model nothing");
            pty.send("\x15")
        }),
    )?;
    assert!(ran.status.success(), "Ctrl+C exits 0: {}", ran.status);
    Ok(())
}

/// What `/mcp` listed is in the saved session as soon as it is on screen: a `kill -9` right
/// then loses none of it, with no later key to save it (larry#685, larry#256).
#[test]
fn tui_journey_kill_nine_keeps_what_mcp_listed() -> Journey {
    // The chat column wraps the row after "it closed before it".
    const ROW: &str = "ends: down (it closed before";
    let (state, work) = fixture()?;
    add(state.path(), "ends", &["/bin/sh", "-c", "exit 0"])?;
    mock_model::run(Config::seeded(12), |mock| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let env = operator(state.path(), mock);
            let mut pty = Pty::open(owner, work.path(), &env)?;
            pty.wait_for(READY)?;
            pty.send("/mcp\r")?;
            pty.wait_for(ROW)?;
            let pid = pty.pid()?;
            let killed = Command::new("kill").args(["-9", &pid]).status()?;
            assert!(killed.success(), "kill -9 {pid} was delivered");
            let (status, _) = pty.finish()?;
            assert!(!status.success(), "kill -9 left a success: {status}");
            let mut fresh = Pty::open(owner, work.path(), &env)?;
            fresh.wait_for(READY)?;
            fresh.send("/resume 1\r")?;
            fresh.wait_for(ROW)?;
            fresh.send(QUIT)?;
            assert_exited(&fresh.finish()?.0, "the resumed frame quits 0");
            Ok(())
        })
    })
}

/// A `kill -9` while a server is being asked leaves it running in a session of its own; the
/// next `/mcp` ends it before it lists (larry#685, larry#242's group in the ledger).
#[test]
fn tui_journey_kill_nine_mid_listing_leaves_no_server_behind() -> Journey {
    let (state, work) = fixture()?;
    let pid_file = state.path().join("orphan.pid");
    let pid_path = pid_file.to_str().ok_or("the state path is not text")?;
    add(
        state.path(),
        "stuck",
        &[
            "/bin/sh",
            "-c",
            "echo $$ > \"$0\"; exec sleep 300",
            pid_path,
        ],
    )?;
    let alive = |pid: &str| -> Journey<bool> {
        let probe = Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()?;
        Ok(probe.success())
    };
    mock_model::run(Config::seeded(13), |mock| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let env = operator(state.path(), mock);
            let mut pty = Pty::open(owner, work.path(), &env)?;
            pty.wait_for(READY)?;
            pty.send("/mcp\r")?;
            let orphan =
                await_event(
                    "the hung server wrote its pid",
                    || match std::fs::read_to_string(&pid_file) {
                        Ok(text) => Ok(Some(text).filter(|text| text.ends_with('\n'))),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                        Err(error) => Err(error.into()),
                    },
                )?;
            let orphan = orphan.trim();
            let pid = pty.pid()?;
            let killed = Command::new("kill").args(["-9", &pid]).status()?;
            assert!(killed.success(), "kill -9 {pid} was delivered");
            assert!(!pty.finish()?.0.success(), "kill -9 left no success");
            assert!(alive(orphan)?, "the server outlives the killed larry");

            let removed = larry(state.path(), &["mcp", "remove", "stuck"])?;
            assert!(removed.status.success(), "remove exits 0");
            add(state.path(), "ends", &["/bin/sh", "-c", "exit 0"])?;
            let mut fresh = Pty::open(owner, work.path(), &env)?;
            fresh.wait_for(READY)?;
            fresh.send("/mcp\r")?;
            fresh.wait_for("ends: down")?;
            assert!(!alive(orphan)?, "the next listing ended server {orphan}");
            fresh.send(QUIT)?;
            assert_exited(&fresh.finish()?.0, "the second frame quits 0");
            Ok(())
        })
    })
}
