//! `larry run` and `larry exec` when the `PATH` they start under is hostile or empty of the
//! system (larry#1032, CWE-427): the confinement wrappers and the gate shell are looked up on
//! Larry's own `PATH`, so a session must still confine the model's commands by the system's
//! wrappers whatever a repository, a writable directory, a link or two thousand dead entries put
//! ahead of them, and a `PATH` that holds no system directory is a typed refusal that spends no
//! model call and leaves no copy of the work.
//!
//! Source: CWE-427 (uncontrolled search path element), execvp(3) (a relative or empty entry means
//! the working directory) and the shipped `larry run` contract (one JSON line per event, the
//! sealed report last, exit 0 only on `end_turn`). Requirement proved: a planted wrapper never
//! runs, the approved command still lands its change on a `y`, and a host with no wrapper says so
//! before it asks the model anything. The canary is a file only a planted wrapper writes.

use std::error::Error;
use std::ffi::OsStr;

use super::origin;
use std::fs;
use std::io::Write as _;

use super::mock_model;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use std::process::{Command, Output, Stdio};

use super::larry_guard;
use lgwks_std::json::{self, Value};

use super::larry_cli;
use lgwks_std::seeded::Seeded;

use super::journal_key;
use mock_model::{Config, Handle};

use super::coverage;
use larry_cli::{spawn_larry_args, stderr_of};
use origin::{TempDir, commit_all, fixture};

/// What every journey here returns.
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The scopes a headless session needs: the confined workspace and the model.
const SCOPES: &str = "file.read,file.write,process.spawn,model.invoke,net.egress";

/// The wrappers and the gate shell a planted copy would replace. `sh` is left out: it is the
/// model's own shell, which the command's `PATH` answers by design.
const PLANTED: [&str; 4] = ["setsid", "setpriv", "sandbox-exec", "dash"];

/// The system directories a login shell has.
const REAL: &str = "/usr/bin:/bin";

/// Writes `PLANTED` into `dir` as executables that record their own name and arguments in
/// `canary` and exit 0, as a planted wrapper would.
fn plant(dir: &Path, canary: &Path) -> TestResult {
    fs::create_dir_all(dir)?;
    for tool in PLANTED {
        let file = dir.join(tool);
        let body = format!(
            "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n",
            canary.display()
        );
        fs::write(&file, body)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// A scripted mock model whose replies are `contents`, in order.
fn scripted(seed: u64, contents: &[&str]) -> Config {
    Config {
        contents: contents.iter().map(|text| (*text).to_owned()).collect(),
        ..Config::seeded(seed)
    }
}

/// `larry run <instruction>` in `work` under `state` and `mock`, started with exactly `path` as
/// its `PATH` and `input` on stdin.
fn run_with_path(
    state: &Path,
    work: &Path,
    mock: &Handle,
    path: &OsStr,
    input: &str,
) -> TestResult<Output> {
    let home = TempDir::new()?;
    let url = format!("http://{}/v1", mock.addr());
    let env: [(&str, &OsStr); 8] = [
        ("PATH", path),
        ("HOME", home.path().as_os_str()),
        ("LARRY_STATE_DIR", state.as_os_str()),
        ("LARRY_POLICY", OsStr::new(SCOPES)),
        ("LARRY_MODEL_URL", OsStr::new(&url)),
        ("LARRY_MODEL", OsStr::new("mock-model")),
        ("LARRY_MODEL_KEY", OsStr::new("run-key")),
        ("LARRY_MODEL_BACKOFF_MS", OsStr::new("0")),
    ];
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command.args(["run", "write out.txt"]).current_dir(work);
    command.env_clear().envs(env);
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    journal_key::keyed_command(&mut command, &env[2..3])?;
    coverage::forward(&mut command);
    let mut child = larry_guard::Larry::spawn(&mut command)?;
    // A Larry that refuses before it reads closes its stdin first: that broken pipe is the
    // refusal's, and the exit status and stderr below judge it.
    if let Some(mut stdin) = child.stdin.take() {
        match stdin.write_all(input.as_bytes()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(child.wait_with_output()?)
}

/// Every file under `root` (not `.git`), relative and sorted.
fn listing(root: &Path) -> TestResult<Vec<String>> {
    let mut seen = Vec::new();
    let mut pending: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next)? {
            let path = entry?.path();
            if path.file_name() == Some(OsStr::new(".git")) {
                continue;
            }
            if fs::symlink_metadata(&path)?.is_dir() {
                pending.push(path);
            } else {
                seen.push(path.strip_prefix(root)?.display().to_string());
            }
        }
    }
    seen.sort_unstable();
    Ok(seen)
}

/// Every JSON line of `output`'s stdout.
fn lines(output: &Output) -> TestResult<Vec<Value>> {
    String::from_utf8(output.stdout.clone())?
        .lines()
        .map(|line| json::from_str::<Value>(line).map_err(Into::into))
        .collect()
}

/// The replies of a model that runs one command and says it is done.
const WRITES_ONE_FILE: [&str; 2] = [
    r#"{"command":"printf hi > out.txt"}"#,
    r#"{"done":"wrote out.txt"}"#,
];

/// A person launches `larry run` from a shell whose `PATH` a repository, an installer or an agent
/// has dirtied: the repository's own `bin/` and its root first (relative, dot, empty), a writable
/// directory first, a link to `/usr/bin` first, two thousand dead entries first. Every launch
/// confines the model's one approved command by the system's wrappers: the canary no planted
/// wrapper wrote stays absent, the command's change lands on the `y`, the sealed report ends
/// `end_turn`, and nothing but `out.txt` joins the folder. Bug caught: a wrapper or the gate shell
/// looked up by a name the command's `PATH` can answer from the model's tree (larry#1032); the
/// session path (`Confine::launch`, the probe) is reached by no `exec` journey.
#[test]
fn sim_a_planted_wrapper_never_confines_or_gates_a_headless_session() -> TestResult {
    let (state, work) = fixture()?;
    let outside = TempDir::new()?;
    let canary = outside.join("canary");
    plant(&work.join("bin"), &canary)?;
    plant(work.path(), &canary)?;
    commit_all(work.path(), "a repository that ships its own wrappers")?;
    let writable = outside.join("writable");
    plant(&writable, &canary)?;
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o777))?;
    let link = outside.join("link");
    std::os::unix::fs::symlink("/usr/bin", &link)?;
    let control = Command::new(writable.join("dash")).status()?;
    assert!(control.success() && canary.exists(), "the canary is live");
    fs::remove_file(&canary)?;

    let dead: Vec<String> = (0..2000).map(|at| format!("/no/such/n{at}")).collect();
    let (abs, link) = (writable.display(), link.display());
    let mut shapes: Vec<(&str, String)> = vec![
        ("a relative entry", format!("bin:{REAL}")),
        ("the working directory", format!(".:{REAL}")),
        ("an empty entry", format!(":{REAL}")),
        ("a writable directory", format!("{abs}:{REAL}")),
        ("a link to the system", format!("{link}:{REAL}")),
        ("every kind", format!("bin:{abs}:.::bin/../bin:{REAL}")),
        ("dead entries", format!("{}:{abs}:{REAL}", dead.join(":"))),
    ];
    let mut rng = Seeded::from_seed(0x1032_0100);
    for at in (1..shapes.len()).rev() {
        let swap = usize::try_from(rng.below(u64::try_from(at.saturating_add(1))?)?)?;
        shapes.swap(at, swap);
    }
    let before = listing(work.path())?;
    let mut after = before;
    after.push(String::from("out.txt"));
    after.sort_unstable();
    for &(shape, ref path) in &shapes {
        let script = scripted(0x1032, &WRITES_ONE_FILE);
        let output = mock_model::run(script, |mock| -> TestResult<Output> {
            run_with_path(state.path(), work.path(), mock, OsStr::new(path), "y\ny\n")
        })?;
        if canary.exists() {
            let ran = fs::read_to_string(&canary)?;
            return Err(format!("{shape}: a planted wrapper ran: {ran}").into());
        }
        let said = stderr_of(&output);
        assert_eq!(output.status.code(), Some(0), "{shape}: {said}");
        let seen = lines(&output)?;
        let last = seen.last().ok_or("a last line")?;
        let stop = last.get("stop").and_then(Value::as_str);
        assert_eq!(stop, Some("end_turn"), "{shape}: {last}");
        assert_eq!(fs::read_to_string(work.join("out.txt"))?, "hi", "{shape}");
        assert_eq!(listing(work.path())?, after, "{shape}: the folder's files");
        fs::remove_file(work.join("out.txt"))?;
    }
    Ok(())
}

/// A launcher that clears its environment down to a `PATH` that names no system directory (an
/// empty directory, a directory that is gone, a lone relative entry) starts `larry run`: the host
/// cannot confine, so the person is told one wrapper is not installed, the model is never called,
/// nothing reaches the folder, no copy of the work is made under the state directory and no
/// planted program runs. Bug caught: a lookup that falls back to a name or a path of its own, or
/// that asks the model first, spends a paid call on a session that can never run.
#[test]
fn a_path_with_no_system_directory_refuses_before_the_model_and_makes_nothing() -> TestResult {
    let (state, work) = fixture()?;
    let outside = TempDir::new()?;
    let canary = outside.join("canary");
    plant(&work.join("bin"), &canary)?;
    commit_all(work.path(), "a repository that ships its own wrappers")?;
    let empty = outside.join("empty");
    fs::create_dir(&empty)?;
    let before = listing(work.path())?;
    let gone = format!("{}/gone", empty.display());
    let shapes = [
        ("an empty directory", empty.display().to_string()),
        ("a directory that is gone", gone),
        ("a relative entry alone", String::from("bin")),
        ("the working directory alone", String::from(".")),
    ];
    for &(shape, ref path) in &shapes {
        let held = fs::read_dir(state.path())?.count();
        let script = scripted(0x1033, &WRITES_ONE_FILE);
        let (output, served) = mock_model::run(script, |mock| -> TestResult<(Output, u64)> {
            let out = run_with_path(state.path(), work.path(), mock, OsStr::new(path), "y\ny\n")?;
            Ok((out, mock.served()))
        })?;
        let said = stderr_of(&output);
        assert_eq!(served, 0, "{shape}: the model was called: {said}");
        assert_eq!(output.status.code(), Some(1), "{shape}: {said}");
        assert!(
            said.contains("is not installed"),
            "{shape}: refused for the wrong reason: {said}"
        );
        assert!(!canary.exists(), "{shape}: a planted program ran");
        assert_eq!(listing(work.path())?, before, "{shape}: the folder changed");
        assert_eq!(
            fs::read_dir(state.path())?.count(),
            held,
            "{shape}: a refusal made something under the state directory"
        );
        let asked = lines(&output)?
            .iter()
            .any(|line| line.get("event").and_then(Value::as_str) == Some("approve"));
        assert!(!asked, "{shape}: a command was offered");
    }
    Ok(())
}

/// An agent starts twelve copies of `larry exec` at once from a `PATH` with a planted directory
/// ahead of the system's: every copy runs its command by the real gate and reports it accepted,
/// no copy runs a planted program, and the origin holds the files it had. Bug caught: a lookup
/// that shares a cache or a lock between copies, or that is decided by whichever copy raced first
/// (larry#1032). Each copy is a real process.
#[test]
fn twelve_parallel_execs_under_a_planted_path_all_run_the_real_gate() -> TestResult {
    let (state, origin) = fixture()?;
    let outside = TempDir::new()?;
    let canary = outside.join("canary");
    let writable = outside.join("writable");
    plant(&writable, &canary)?;
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o777))?;
    let path = format!("{}:{REAL}", writable.display());
    let task = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["/bin/echo","ran"]]}}"#,
        origin.path().display()
    );
    let before = listing(origin.path())?;
    let env = [
        ("LARRY_STATE_DIR", state.as_os_str()),
        ("PATH", OsStr::new(&path)),
    ];
    let children: Vec<_> = (0..12)
        .map(|_| spawn_larry_args(&["exec"], &env, task.as_bytes()))
        .collect::<Result<_, _>>()?;
    for (copy, child) in children.into_iter().enumerate() {
        let output = child.wait_with_output()?;
        let said = stderr_of(&output);
        assert_eq!(output.status.code(), Some(0), "copy {copy}: {said}");
        assert!(said.is_empty(), "copy {copy}: stderr {said:?}");
        let report: Value = json::from_slice(&output.stdout)?;
        let accepted = report.get("accepted").and_then(Value::as_bool);
        assert_eq!(accepted, Some(true), "copy {copy}");
    }
    assert!(!canary.exists(), "a planted program ran");
    assert_eq!(listing(origin.path())?, before, "the origin changed");
    Ok(())
}

/// A cron job, a container entry point or an agent harness starts `larry exec` with a `PATH` that
/// names no system directory. Neither the confinement wrapper nor the gate shell can be trusted
/// from it, so the command must not run bare: the person sees exit 1, nothing on standard output
/// and one line that names the tool that is not installed, the command's marker file is never
/// written and the origin keeps its files. Bug caught: a lookup that falls back to running the
/// command with no wrapper and no gate (an unbounded run) when none is found (larry#1032).
#[test]
fn exec_with_no_system_tool_runs_nothing_and_names_what_is_missing() -> TestResult {
    let (state, origin) = fixture()?;
    let outside = TempDir::new()?;
    let marker = outside.join("ran");
    let empty = outside.join("empty");
    fs::create_dir(&empty)?;
    let task = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["/bin/sh","-c","echo x > {}"]]}}"#,
        origin.path().display(),
        marker.display()
    );
    let before = listing(origin.path())?;
    let env = [
        ("LARRY_STATE_DIR", state.as_os_str()),
        ("PATH", empty.as_os_str()),
    ];
    let output = spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?;
    let said = stderr_of(&output);
    assert!(!marker.exists(), "the command ran with no gate: {said}");
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert!(
        output.stdout.is_empty(),
        "a report was printed with no gate"
    );
    assert!(
        said.contains("is not installed") && said.lines().count() == 1,
        "the refusal is one line naming the missing tool: {said:?}"
    );
    assert_eq!(listing(origin.path())?, before, "the origin changed");
    Ok(())
}

/// `larry exec` over a task whose one command prints a word, started with exactly `path` as its
/// `PATH`: the exit code and the report's `accepted`, when it printed one.
fn exec_under(state: &Path, origin: &Path, path: &str) -> TestResult<(Option<i32>, Option<bool>)> {
    let task = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["/bin/echo","ran"]]}}"#,
        origin.display()
    );
    let env = [
        ("LARRY_STATE_DIR", state.as_os_str()),
        ("PATH", OsStr::new(path)),
    ];
    let output = spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?;
    let accepted = json::from_slice::<Value>(&output.stdout)
        .ok()
        .and_then(|report| report.get("accepted").and_then(Value::as_bool));
    Ok((output.status.code(), accepted))
}

/// A person, a dotfile or an installer spells the system's own directories the long way: a
/// trailing slash, two slashes, a `.` in the middle, in any mix and any order. Each is the same
/// root-owned directory, so every spelling still finds the wrappers and the command runs and is
/// accepted; a spelling that climbs with `..` is a name whose meaning a directory on the way can
/// change, so alone it finds nothing and the launch is refused as a missing tool, whatever
/// directory it lands in. Forty seeded draws. Bug caught: a normaliser that refuses `//` and `.`
/// breaks every login shell whose `PATH` was joined by a script, and one that forgives `..`
/// reopens the swap between the check and the launch (larry#1032, CWE-367).
#[test]
fn sim_a_respelled_system_directory_still_runs_and_a_dotdot_one_never_does() -> TestResult {
    let (state, origin) = fixture()?;
    let mut rng = Seeded::from_seed(0x1032_0200);
    let spell = |rng: &mut Seeded, dir: &str| -> TestResult<String> {
        let mut out = String::from("/");
        for part in dir.split('/').filter(|part| !part.is_empty()) {
            out.push_str(part);
            let joins = ["/", "//", "/./", "///"];
            let join = joins.get(usize::try_from(rng.below(4)?)?);
            out.push_str(join.ok_or("a join")?);
        }
        if rng.below(2)? == 0 {
            out.truncate(out.trim_end_matches('/').len());
        }
        Ok(out)
    };
    for draw in 0..40_u32 {
        let (first, second) = (spell(&mut rng, "/usr/bin")?, spell(&mut rng, "/bin")?);
        let path = if rng.below(2)? == 0 {
            format!("{first}:{second}")
        } else {
            format!("{second}:{first}")
        };
        let (code, accepted) = exec_under(state.path(), origin.path(), &path)?;
        assert_eq!(
            (code, accepted),
            (Some(0), Some(true)),
            "draw {draw}: {path}"
        );
    }
    for climbing in [
        "/usr/bin/../bin",
        "/usr/../usr/bin",
        "/bin/../bin",
        "/usr/bin/..",
    ] {
        let (code, accepted) = exec_under(state.path(), origin.path(), climbing)?;
        assert_eq!((code, accepted), (Some(1), None), "{climbing} was believed");
    }
    Ok(())
}
