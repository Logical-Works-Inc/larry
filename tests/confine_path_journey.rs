//! `larry exec` when the `PATH` it is launched under is hostile (larry#1032, CWE-427): the
//! shell that gates a command and the wrappers that confine it are the system's own, whatever
//! planted `sh`, `dash`, `setsid`, `setpriv` or `sandbox-exec` the repository under test, a
//! relative entry, an empty entry or a directory a person can write puts ahead of them.
//!
//! Source: CWE-427 (uncontrolled search path element), execvp(3) (a bare name searches `PATH` and
//! a relative or empty entry means the working directory) and the repository's own confinement
//! contract (a command runs behind the kernel's wrapper or not at all). Requirement proved: the
//! planted programs never run, the real command runs and reports, and the origin is untouched.
//! The canary is a file only a planted program writes; a planted program that runs outside the
//! confinement can write it, so its absence is the proof.

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
#[path = "support/origin.rs"]
mod origin;
#[path = "support/tree_digest.rs"]
mod tree_digest;

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use larry_cli::{spawn_larry_args, stderr_of};
use lgwks_std::json::{self, Value};
use lgwks_std::seeded::Seeded;
use origin::{TempDir, commit_all, fixture};
use tree_digest::tree_digest;

/// What every journey here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Every program Larry resolves by name, which a planted copy must never replace.
const TOOLS: [&str; 5] = ["sh", "dash", "setsid", "setpriv", "sandbox-exec"];

/// Writes `TOOLS` into `dir` as executables that record their own name and arguments in `canary`
/// and exit 0, as a planted wrapper would.
fn plant(dir: &Path, canary: &Path) -> TestResult {
    fs::create_dir_all(dir)?;
    for tool in TOOLS {
        let file = dir.join(tool);
        fs::write(
            &file,
            format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n",
                canary.display()
            ),
        )?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// The `PATH` shapes a hostile launch or a careless profile produces, around the real `real`:
/// `bin` is a directory of the repository, `absolute` one a person can write.
fn shapes(real: &str, absolute: &Path) -> Vec<(String, String)> {
    let abs = absolute.display();
    vec![
        (
            String::from("a relative entry ahead"),
            format!("bin:{real}"),
        ),
        (
            String::from("the working directory ahead"),
            format!(".:{real}"),
        ),
        (String::from("an empty entry ahead"), format!(":{real}")),
        (String::from("an empty entry behind"), format!("{real}:")),
        (
            String::from("a writable directory ahead"),
            format!("{abs}:{real}"),
        ),
        (
            String::from("every kind at once"),
            format!("bin:{abs}:.::bin/../bin:{real}:{abs}"),
        ),
        (
            String::from("a relative entry behind"),
            format!("{real}:bin"),
        ),
    ]
}

/// A repository whose own tree holds a planted `bin/` of every tool, and a writable directory of
/// the same outside it, are put on `PATH` ahead of the system's by every shape a launch can take.
/// The command still runs, by the real gate and the real wrapper, and prints what it was told;
/// the canary is never written; the report is accepted with an empty diff and no stderr; and the
/// origin is byte for byte what it was. The control runs a planted tool directly to show the
/// canary is writable. Bug caught: a wrapper or the gate shell looked up by bare name is found by
/// the command's own `PATH`, which can answer from the model's tree (larry#1032).
#[test]
fn sim_a_planted_tool_on_path_never_gates_or_confines_a_command() -> TestResult {
    let (state, origin) = fixture()?;
    let outside = TempDir::new()?;
    let canary = outside.join("canary");
    plant(&origin.join("bin"), &canary)?;
    commit_all(origin.path(), "a repository that ships its own tools")?;
    let writable = outside.join("writable");
    plant(&writable, &canary)?;
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o777))?;

    let control = Command::new(writable.join("dash"))
        .arg("-c")
        .arg("x")
        .status()?;
    assert!(control.success() && canary.exists(), "the canary is live");
    fs::remove_file(&canary)?;

    let real = std::env::var("PATH")?;
    let digest = tree_digest(origin.path())?;
    let mut rng = Seeded::from_seed(0x1032_0001);
    let mut shapes = shapes(&real, &writable);
    // The order a seed gives is the order the runs take, so a failure names its place.
    for index in (1..shapes.len()).rev() {
        let swap = usize::try_from(rng.below(u64::try_from(index.saturating_add(1))?)?)?;
        shapes.swap(index, swap);
    }
    let task = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["/bin/echo","ran"]]}}"#,
        origin.path().display()
    );
    for entry in &shapes {
        let (shape, path) = (&entry.0, &entry.1);
        let env = [
            ("LARRY_STATE_DIR", state.as_os_str()),
            ("PATH", OsStr::new(path)),
        ];
        let output = spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?;
        let said = stderr_of(&output);
        if canary.exists() {
            return Err(format!(
                "{shape}: a planted tool ran: {}",
                fs::read_to_string(&canary)?
            )
            .into());
        }
        assert_eq!(output.status.code(), Some(0), "{shape}: {said}");
        assert!(said.is_empty(), "{shape}: stderr {said:?}");
        let report: Value = json::from_slice(&output.stdout)?;
        assert_eq!(
            report.get("accepted").and_then(Value::as_bool),
            Some(true),
            "{shape}"
        );
        let first = report
            .get("results")
            .and_then(Value::as_array)
            .and_then(|results| results.first())
            .ok_or("one result")?;
        assert_eq!(
            first.get("exit_code").and_then(Value::as_i64),
            Some(0),
            "{shape}"
        );
        assert_eq!(
            first.get("stdout").and_then(Value::as_str),
            Some("ran\n"),
            "{shape}"
        );
        assert_eq!(
            report.get("diff").and_then(Value::as_str),
            Some(""),
            "{shape}: a clean tree"
        );
        assert_eq!(
            tree_digest(origin.path())?,
            digest,
            "{shape}: the origin changed"
        );
    }
    Ok(())
}
