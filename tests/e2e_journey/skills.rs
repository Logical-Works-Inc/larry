//! `/skills` through the shipped binary (larry#795): a session sends the model the `SKILL.md`
//! files of the folder and of the person, `/skills off` holds one back, the choice is the
//! tenant's own, and a linked skill is never read. Source: Agent Skills (agentskills.io,
//! `.agents/skills/<name>/SKILL.md`), CWE-59 (link following).

use super::*;

/// The verdict of a session that ran no command, painted from its sealed report.
const SEALED: &str = "not accepted";

/// Writes `.agents/skills/<name>/SKILL.md` under `root` with `rule` as its body.
fn skill(root: &Path, name: &str, rule: &str) -> Journey {
    let folder = root.join(".agents/skills").join(name);
    std::fs::create_dir_all(&folder)?;
    let text = format!("---\nname: {name}\ndescription: {name}\n---\n{rule}\n");
    std::fs::write(folder.join("SKILL.md"), text)?;
    Ok(())
}

/// The first request of one session for `tenant` after the person typed `commands`, each
/// command's answer awaited on screen before the next.
fn session(
    state: &origin::TempDir,
    work: &Path,
    home: &Path,
    tenant: &'static str,
    commands: &[(&str, &str)],
) -> Journey<String> {
    let replies = [r#"{"done":"greeted-once"}"#];
    super::mock_model::run(scripted(795, &replies), |mock| -> Journey<String> {
        std::thread::scope(|owner| {
            let mut env = operator(state.path(), mock);
            env.push(("LARRY_TENANT", tenant.into()));
            env.push(("HOME", home.as_os_str().to_owned()));
            let mut pty = Pty::open(owner, work, &env)?;
            pty.wait_for(READY)?;
            for &(command, answer) in commands {
                pty.send(command)?;
                pty.send("\r")?;
                pty.wait_for(answer)?;
            }
            assert_eq!(mock.served(), 0, "/skills called the model");
            pty.send("say hello\r")?;
            // The pane's receipt arrives only once the session has ended.
            pty.wait_for(SEALED)?;
            pty.send(QUIT)?;
            let (status, _) = pty.finish()?;
            assert_exited(&status, "exits 0 after /skills");
            let requests = mock.requests();
            let first = requests.first().ok_or("the model saw no request")?;
            Ok(String::from_utf8_lossy(first).into_owned())
        })
    })
}

/// The person lists the skills, turns one off and gives a task: the model is sent every other
/// skill and not that one, in this session and the next. Another tenant of the same state
/// directory still sends it. A skill reached through a link is listed as refused and none of
/// the linked bytes is sent.
#[test]
fn tui_journey_a_skill_turned_off_is_not_sent_to_the_model() -> Journey {
    let (state, work) = fixture()?;
    let (_state, home) = fixture()?;
    let (_other, outside) = fixture()?;
    skill(work.path(), "alpha", "ALPHA-RULE-41c")?;
    skill(work.path(), "beta", "BETA-RULE-9d2")?;
    skill(home.path(), "gamma", "GAMMA-RULE-77a")?;
    skill(outside.path(), "delta", "DELTA-SECRET-0f3")?;
    std::os::unix::fs::symlink(
        outside.path().join(".agents/skills/delta"),
        work.path().join(".agents/skills/delta"),
    )?;
    origin::commit_all(work.path(), "skills")?;

    let first = session(
        &state,
        work.path(),
        home.path(),
        "acme",
        &[
            ("/skills", "delta  not loaded: a link"),
            ("/skills off beta", "beta is off"),
            ("/skills", "beta  off"),
        ],
    )?;
    assert!(first.contains("ALPHA-RULE-41c"), "{first}");
    assert!(first.contains("GAMMA-RULE-77a"), "{first}");
    assert!(!first.contains("BETA-RULE-9d2"), "{first}");
    assert!(!first.contains("DELTA-SECRET-0f3"), "{first}");

    let later = session(&state, work.path(), home.path(), "acme", &[])?;
    assert!(!later.contains("BETA-RULE-9d2"), "{later}");

    let other = session(&state, work.path(), home.path(), "globex", &[])?;
    assert!(other.contains("BETA-RULE-9d2"), "{other}");

    let again = session(
        &state,
        work.path(),
        home.path(),
        "acme",
        &[("/skills on beta", "beta is on")],
    )?;
    assert!(again.contains("BETA-RULE-9d2"), "{again}");
    Ok(())
}
