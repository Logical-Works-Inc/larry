//! The session-acceptance journey of `larry eval` (larry#217), split from
//! `tests/eval_journey.rs` so each file stays one responsibility. Source: the matched
//! task set's `session-path` task, whose verifier owns the reward (INVARIANTS.md).
//! Requirement proved: a session that ends its turn is accepted only when every
//! acceptance command passes in the origin it worked in.

use crate::eval_arm::{FLASH, Ran, TestResult, operator, origins_left, score_arm};
use crate::json_at::At;
use crate::mock_model::{Config, Handle};
use crate::temp_dir::TempDir;
use lgwks_std::json::json;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

/// A one-task session set named `name` whose acceptance is `acceptance`.
fn session_set(name: &str, acceptance: &str) -> String {
    json!({
        "name": name,
        "tasks": [{
            "id": "session-path",
            "files": {"README.md": format!("# {name}\n")},
            "goal": "write session.txt",
            "path": "session",
            "write": ["session.txt"],
            "acceptance": [acceptance],
        }],
    })
    .to_string()
}

/// Runs `set` against the mock, whose session first runs `command_reply` then
/// reports done, and returns the run. The session works on the host exactly as
/// `larry acp` runs it, so the arm grants `model.command` the way a Harbor task
/// container's operator does.
fn run_session_task(state: &TempDir, set: &str, command_reply: &str) -> TestResult<Ran> {
    let config = Config {
        contents: vec![command_reply.to_owned(), String::from(r#"{"done":"ok"}"#)],
        ..Config::seeded(7)
    };
    crate::mock_model::run(config, |handle: &Handle| {
        let mut env = operator(state, handle.addr(), &FLASH, "3");
        env.push((
            "LARRY_POLICY",
            OsString::from(
                "file.read,file.write,process.spawn,model.invoke,model.command,net.egress",
            ),
        ));
        let ran = score_arm(&env, set.as_bytes())?;
        assert_eq!(handle.served(), 2, "the command reply and the done reply");
        Ok::<_, Box<dyn std::error::Error>>(ran)
    })
}

/// The card's one result, proved to be the session path with `outcome`.
fn check_session_result(ran: &Ran, outcome: &str) -> TestResult {
    let card = ran.card()?;
    let result = card["results"]
        .as_array()
        .ok_or("results")?
        .first()
        .ok_or("one result")?;
    assert_eq!(result["id"], "session-path", "the one task");
    assert_eq!(result["path"], "session", "the result names its path");
    assert_eq!(result["outcome"], outcome, "the session scores {outcome}");
    Ok(())
}

/// A directory holding `git` alone, found on this process's PATH: the PATH of a host that can
/// make an origin and has no `sh` to run a verifier. A git hook puts `git --exec-path` first on
/// PATH, and Apple's `git` linked from there looks for its helpers in an Xcode that may not be
/// installed, so the one taken is the first that finds them from the link.
fn git_alone() -> TestResult<TempDir> {
    git_alone_on(&std::env::var_os("PATH").ok_or("PATH is unset")?)
}

/// `git_alone` over `path`. A `git` that cannot be started, that fails or that finds no helpers
/// from the link is passed over, as a lookup passes over what it cannot run, and the refusal says
/// why for each.
fn git_alone_on(path: &OsStr) -> TestResult<TempDir> {
    let tools = TempDir::new()?;
    let link = tools.join("git");
    let mut passed_over = Vec::new();
    for git in std::env::split_paths(path).map(|directory| directory.join("git")) {
        if !git.is_file() {
            continue;
        }
        symlink(&git, &link)?;
        // The environment the executor gives git: nothing but PATH, so no GIT_EXEC_PATH.
        let mut asked = std::process::Command::new(&link);
        asked
            .arg("--exec-path")
            .env_clear()
            .env("PATH", tools.as_os_str());
        crate::coverage::forward(&mut asked);
        match asked.output() {
            Ok(ran) if ran.status.success() && holds_upload_pack(&ran.stdout) => {
                return Ok(tools);
            }
            Ok(ran) => passed_over.push(format!("{}: {}", git.display(), ran.status)),
            Err(cause) => passed_over.push(format!("{}: {cause}", git.display())),
        }
        std::fs::remove_file(&link)?;
    }
    Err(format!("no git on PATH finds its helpers from a link: {passed_over:?}").into())
}

/// Whether the directory `git --exec-path` printed holds the helper a clone starts.
fn holds_upload_pack(printed: &[u8]) -> bool {
    Path::new(OsStr::from_bytes(printed.trim_ascii_end()))
        .join("git-upload-pack")
        .is_file()
}

/// A `git` that `git_alone` must pass over, each one a thing a hook's or an operator's PATH can
/// put in front of the real one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unfit {
    /// The directory holds no `git`.
    Absent,
    /// It exits 0 and names no helpers.
    Silent,
    /// It fails.
    Failing,
    /// It names a directory with no helpers in it, as a lone `git` built for a missing Xcode does.
    NoHelpers,
    /// Its link leads nowhere.
    Dangling,
    /// Nobody may execute it, so it cannot be started.
    Unstartable,
}

const UNFIT: [Unfit; 6] = [
    Unfit::Absent,
    Unfit::Silent,
    Unfit::Failing,
    Unfit::NoHelpers,
    Unfit::Dangling,
    Unfit::Unstartable,
];

impl Unfit {
    /// Makes `directory` hold this `git`. The ones that run are links to system programs, so no
    /// test executes a file it has just written.
    fn put(self, directory: &Path) -> TestResult {
        std::fs::create_dir(directory)?;
        let git = directory.join("git");
        match self {
            Self::Absent => {}
            Self::Silent => symlink("/usr/bin/true", git)?,
            Self::Failing => symlink("/usr/bin/false", git)?,
            Self::NoHelpers => symlink("/bin/echo", git)?,
            Self::Dangling => symlink(directory.join("nothing"), git)?,
            Self::Unstartable => {
                std::fs::write(&git, "#!/bin/sh\nexit 0\n")?;
                std::fs::set_permissions(git, std::fs::Permissions::from_mode(0o644))?;
            }
        }
        Ok(())
    }
}

/// The PATHs the sim builds.
const PATHS: u64 = 64;

/// larry#642: whatever sits ahead of it, the `git` linked alone is the first one that finds its
/// helpers from the link, and a PATH with none is refused.
#[test]
fn sim_git_alone_takes_the_first_git_that_finds_its_helpers() -> TestResult {
    let fit = git_alone()?;
    let mut met = Vec::new();
    for seed in 0..PATHS {
        let mut rng = crate::rng::Rng(seed);
        let host = TempDir::new()?;
        let mut path: Vec<PathBuf> = Vec::new();
        let mut ahead = Vec::new();
        for place in 0..=rng.index(4)? {
            let unfit = *UNFIT.get(rng.index(6)?).ok_or("an unfit git")?;
            let directory = host.join(format!("ahead-{place}"));
            unfit.put(&directory)?;
            path.push(directory.clone());
            ahead.push((unfit, directory));
            met.push(unfit);
        }

        let refused = match git_alone_on(&std::env::join_paths(&path)?) {
            Ok(_) => return Err(format!("seed {seed}: an unfit git was taken").into()),
            Err(refused) => refused.to_string(),
        };
        assert!(
            refused.starts_with("no git on PATH finds its helpers from a link"),
            "seed {seed}: {refused}"
        );
        for &(unfit, ref directory) in &ahead {
            let tried = !matches!(unfit, Unfit::Absent | Unfit::Dangling);
            let named = format!("{}:", directory.join("git").display());
            assert_eq!(
                refused.contains(&named),
                tried,
                "seed {seed}: the refusal says why each git it tried was passed over, \
                 {unfit:?}: {refused}"
            );
        }

        let behind = host.join("behind");
        std::fs::create_dir(&behind)?;
        symlink(fit.join("git"), behind.join("git"))?;
        path.push(fit.to_path_buf());
        path.push(behind);
        let tools = git_alone_on(&std::env::join_paths(&path)?)
            .map_err(|cause| format!("seed {seed}: {cause}"))?;
        assert_eq!(
            std::fs::read_link(tools.join("git"))?,
            fit.join("git"),
            "seed {seed}: the first fit git on PATH is the one linked"
        );
    }
    for unfit in UNFIT {
        assert!(met.contains(&unfit), "no seed built {unfit:?}");
    }
    Ok(())
}

/// Runs `set` on a PATH with no `sh` and checks the arm stopped at `id` naming the missing
/// program, with no outcome scored and no origin left.
fn check_stopped_without_sh(set: &str, id: &str, reply: &str) -> TestResult {
    check_stopped(&git_alone()?, set, id, reply)
}

/// A PATH of `git` and an `sh` holding `body` with `mode`, which the kernel will not execute.
fn broken_sh(body: &[u8], mode: u32) -> TestResult<TempDir> {
    let tools = git_alone()?;
    std::fs::write(tools.join("sh"), body)?;
    std::fs::set_permissions(tools.join("sh"), std::fs::Permissions::from_mode(mode))?;
    Ok(tools)
}

/// Runs the session set and the brief set with the `sh` of `body` and `mode`, and checks each arm
/// stopped naming it.
fn check_stopped_by_sh(name: &str, body: &[u8], mode: u32) -> TestResult {
    let tools = broken_sh(body, mode)?;
    check_stopped(
        &tools,
        &session_set(name, "true"),
        "session-path",
        r#"{"done":"ok"}"#,
    )?;
    let brief = json!({
        "name": name,
        "tasks": [crate::eval_arm::task("brief", 1, &[])],
    })
    .to_string();
    check_stopped(&tools, &brief, "brief", "generated\n")
}

/// Runs `set` with `tools` as the PATH and checks the arm stopped at `id` naming `sh`, with no
/// outcome scored and no origin left.
fn check_stopped(tools: &TempDir, set: &str, id: &str, reply: &str) -> TestResult {
    let state = TempDir::new()?;
    let config = Config {
        contents: vec![reply.to_owned()],
        ..Config::seeded(7)
    };
    let ran = crate::mock_model::run(config, |handle: &Handle| {
        let mut env = operator(&state, handle.addr(), &FLASH, "1");
        env.push((
            "LARRY_POLICY",
            OsString::from(
                "file.read,file.write,process.spawn,model.invoke,model.command,net.egress",
            ),
        ));
        env.push(("PATH", tools.as_os_str().to_owned()));
        score_arm(&env, set.as_bytes())
    })?;
    assert_eq!(ran.code, Some(1), "a stopped arm exits 1: {}", ran.stderr);
    let card = ran.card()?;
    assert_eq!(card["complete"], false, "the card says it is partial");
    assert_eq!(
        card["rejected"], 0,
        "a verifier that never ran rejects nothing: {card}"
    );
    assert_eq!(*card.at("/stopped/task")?, id, "the stopping task is named");
    let cause = card.at("/stopped/cause")?.as_str().ok_or("stopped cause")?;
    assert!(
        cause.contains("could not run sh"),
        "the typed cause names the program: {cause}"
    );
    assert_eq!(origins_left(&state)?, 0, "every origin removed");
    Ok(())
}

/// larry#598: a session that ended its turn on a host with no `sh` was never judged, so the arm
/// stops at its task instead of scoring it rejected. The session itself runs no command.
#[test]
fn a_session_verifier_missing_from_path_stops_the_arm() -> TestResult {
    check_stopped_without_sh(
        &session_set("unjudged", "true"),
        "session-path",
        r#"{"done":"ok"}"#,
    )
}

/// larry#598: the brief path's verifier runs behind the confinement's wrapper, which would report
/// a missing `sh` as an exit code of its own; the arm stops the same way.
#[test]
fn a_brief_verifier_missing_from_path_stops_the_arm() -> TestResult {
    let set = json!({
        "name": "unjudged-brief",
        "tasks": [crate::eval_arm::task("brief", 1, &[])],
    })
    .to_string();
    check_stopped_without_sh(&set, "brief", "generated\n")
}

/// larry#631: a verifier whose `#!` interpreter is missing was never run, so the arm stops.
#[test]
fn a_verifier_with_a_missing_interpreter_stops_the_arm() -> TestResult {
    check_stopped_by_sh("interpreter", b"#!/larry-no-such-interpreter\n", 0o755)
}

/// larry#631: a verifier this user may not execute was never run, so the arm stops.
#[test]
fn a_verifier_without_execute_permission_stops_the_arm() -> TestResult {
    check_stopped_by_sh("mode", b"#!/bin/sh\nexit 0\n", 0o644)
}

/// larry#631: a file of random bytes marked executable is ENOEXEC; libc would have run it under
/// `/bin/sh` and its exit would have read as a rejection.
#[test]
fn a_verifier_the_kernel_cannot_execute_stops_the_arm() -> TestResult {
    check_stopped_by_sh("bytes", b"\x00\x01\x02\x03exit 0\n", 0o755)
}

/// The head of an executable for a CPU this host does not run: a `PowerPC` Mach-O on macOS, an
/// ELF of no machine elsewhere.
const OTHER_CPU: &[u8] = if cfg!(target_os = "macos") {
    b"\xcf\xfa\xed\xfe\x12\x00\x00\x01\x00\x00\x00\x00\x02\x00\x00\x00"
} else {
    b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\xfe\xff"
};

/// larry#631: a verifier built for another CPU was never run, so the arm stops. On macOS the
/// confinement answers it with an exit code of its own.
#[test]
fn a_verifier_for_another_cpu_stops_the_arm() -> TestResult {
    check_stopped_by_sh("arch", OTHER_CPU, 0o755)
}

/// larry#631: a verifier that itself exits 126 or 127 ran, so its task is rejected and the arm
/// goes on.
#[test]
fn a_verifier_that_exits_as_a_wrapper_would_is_still_a_rejection() -> TestResult {
    for code in ["exit 126", "exit 127"] {
        let state = TempDir::new()?;
        let ran = run_session_task(
            &state,
            &session_set("own-exit", code),
            r#"{"command":"true"}"#,
        )?;
        assert_eq!(
            ran.code,
            Some(0),
            "{code}: the arm completes: {}",
            ran.stderr
        );
        check_session_result(&ran, "rejected")?;
    }
    Ok(())
}

/// scored-by-acceptance (larry#217): a session task whose commands all exit 0 but
/// whose acceptance fails is rejected, and its card result names its path. Catches
/// a scorer that accepts a session for its commands alone without running the set's
/// verifier.
#[test]
fn a_session_task_whose_commands_pass_but_miss_the_acceptance_is_rejected() -> TestResult {
    let state = TempDir::new()?;
    let set = session_set("missed", "test -s session.txt");
    let ran = run_session_task(&state, &set, r#"{"command":"true"}"#)?;
    assert_eq!(
        ran.code,
        Some(0),
        "a rejection still prints its card: {}",
        ran.stderr
    );
    check_session_result(&ran, "rejected")?;
    assert_eq!(origins_left(&state)?, 0, "every origin removed");
    Ok(())
}

/// scored-by-acceptance (larry#217): a session task whose commands pass and whose
/// acceptance passes is accepted, and its card result names its path. The acceptance
/// sleeps past the runner's cancel poll, so a runner that reports cancelled is
/// observed as rejected instead.
#[test]
fn a_session_task_whose_commands_and_acceptance_pass_is_accepted() -> TestResult {
    let state = TempDir::new()?;
    let set = session_set("kept", "sleep 2 && test -s session.txt");
    let command = r#"{"command":"printf 'session\n' > session.txt"}"#;
    let ran = run_session_task(&state, &set, command)?;
    assert_eq!(
        ran.code,
        Some(0),
        "an acceptance prints its card: {}",
        ran.stderr
    );
    check_session_result(&ran, "accepted")?;
    assert_eq!(origins_left(&state)?, 0, "every origin removed");
    Ok(())
}
