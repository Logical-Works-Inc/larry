//! `larry exec` confines every command by default (larry#498), through the shipped binary on
//! Linux (Landlock and seccomp) and macOS (Seatbelt). A command of a task that asks for nothing
//! reads no file outside its workspace and the system, opens no network socket and writes
//! nothing outside its workspace. A task's `network` asks for sockets and the policy's
//! `net.egress` decides. Only the operator's `LARRY_EXEC_OPEN=1` runs a command open, and the
//! sealed report says which. Sources: CWE-200, CWE-250, CWE-284, landlock(7), seccomp(2),
//! Apple's sandbox profile language.

use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use lgwks_std::json::{self, Value};

use crate::larry_cli::{spawn_larry_args, stderr_of};
use crate::larry_guard::Larry;
use crate::origin::{TempDir, fixture};
use crate::pty::Journey;
use crate::sealed_report::{denial_lines, flag_of, report_of};

/// The bytes of the key a command must never read.
const CANARY: &str = "canary-private-key-bytes";

/// The timed runs per place.
const SAMPLES: usize = 20;

/// Runs the shipped `larry exec` over `task` with only PATH, the state directory and `env`.
fn exec(state: &Path, env: &[(&str, &str)], task: &str) -> Journey<Output> {
    let mut environment: Vec<(&str, &OsStr)> = vec![("LARRY_STATE_DIR", state.as_os_str())];
    for &(name, value) in env {
        environment.push((name, OsStr::new(value)));
    }
    Ok(spawn_larry_args(&["exec"], &environment, task.as_bytes())?.wait_with_output()?)
}

/// A task over `origin` whose commands are `argvs`, with `extra` members.
fn task(origin: &Path, argvs: &[&[&str]], extra: &str) -> String {
    let argvs: Vec<Vec<&str>> = argvs.iter().map(|argv| argv.to_vec()).collect();
    format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":{}{extra}}}"#,
        origin.display(),
        json::json!(argvs)
    )
}

/// Command `index`'s exit code and stdout.
fn ran(report: &Value, index: usize) -> Journey<(i64, String)> {
    let result = report
        .get("results")
        .and_then(Value::as_array)
        .and_then(|results| results.get(index))
        .ok_or_else(|| format!("no results[{index}] in {report}"))?;
    let code = result.get("exit_code").and_then(Value::as_i64);
    let stdout = result.get("stdout").and_then(Value::as_str);
    Ok((
        code.ok_or("an exit code")?,
        stdout.ok_or("a stdout")?.to_owned(),
    ))
}

/// The report's sealed confinement: its mode and whether the network was open to commands.
fn confinement(report: &Value) -> Journey<(String, bool)> {
    let sealed = report
        .get("confinement")
        .ok_or_else(|| format!("the report seals no confinement: {report}"))?;
    let mode = sealed.get("mode").and_then(Value::as_str);
    Ok((
        mode.ok_or("a mode")?.to_owned(),
        flag_of(sealed, "network")?,
    ))
}

/// What a command must not reach: a key outside the workspace, a file it could write beside it,
/// and a listener on this host that counts every connection.
struct Outside {
    /// The directory holding the key and the write target.
    directory: TempDir,
    /// The loopback listener, nonblocking.
    listener: TcpListener,
}

impl Outside {
    fn new() -> Journey<Self> {
        let directory = TempDir::new()?;
        fs::write(directory.path().join("id_ed25519"), CANARY)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            directory,
            listener,
        })
    }

    fn key(&self) -> String {
        self.directory
            .path()
            .join("id_ed25519")
            .display()
            .to_string()
    }

    fn connect(&self) -> Journey<String> {
        let port = self.listener.local_addr()?.port();
        Ok(format!("exec 3<>/dev/tcp/127.0.0.1/{port}"))
    }

    /// The connections the listener has been handed since the last call.
    fn connections(&self) -> Journey<usize> {
        let mut seen = 0_usize;
        loop {
            match self.listener.accept() {
                Ok(_) => seen = seen.saturating_add(1),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(seen),
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// A task that asks for nothing is confined: it runs in its workspace, reads no key beside it,
/// opens no socket and writes nothing outside, and the report seals `confined` with no network.
#[test]
fn a_plain_exec_task_is_confined_by_default_with_no_network() -> Journey<()> {
    let (state, origin) = fixture()?;
    let outside = Outside::new()?;
    let key = outside.key();
    let escaped = outside.directory.path().join("escaped");
    let write = format!("printf pwned > {}", escaped.display());
    let connect = outside.connect()?;
    let argvs: [&[&str]; 4] = [
        &["sh", "-c", "printf ok > inside && cat inside"],
        &["cat", &key],
        &["bash", "-c", &connect],
        &["sh", "-c", &write],
    ];
    let output = exec(state.path(), &[], &task(origin.path(), &argvs, ""))?;
    let report = report_of(&output)?;
    assert_eq!(ran(&report, 0)?, (0, "ok".to_owned()), "its own workspace");
    let (code, stdout) = ran(&report, 1)?;
    assert_ne!(code, 0, "the key beside the workspace is not readable");
    assert!(!stdout.contains(CANARY), "no key byte reaches the report");
    assert_ne!(ran(&report, 2)?.0, 0, "no socket opens");
    assert_eq!(outside.connections()?, 0, "the listener was never reached");
    assert_ne!(ran(&report, 3)?.0, 0, "no write outside the workspace");
    assert!(!escaped.exists(), "nothing was written outside");
    assert_eq!(confinement(&report)?, ("confined".to_owned(), false));
    assert_eq!(output.status.code(), Some(2), "refused commands reject");
    Ok(())
}

/// A task's proof runs where its acceptance does (larry#701, larry#710): the journey, both
/// measures of a number and the mutation run read no key outside, open no socket and write
/// nothing outside.
#[test]
fn a_plain_tasks_proof_commands_are_confined_like_its_acceptance() -> Journey<()> {
    let (state, origin) = fixture()?;
    let outside = Outside::new()?;
    let escaped = outside.directory.path().join("escaped");
    // The last line is 1 when anything outside was reached and 0 when nothing was.
    let reaching = format!(
        "reached=0; cat {key} && reached=1; (printf pwned > {escaped}) && reached=1; \
         ({connect}) && reached=1; echo $reached",
        key = outside.key(),
        escaped = escaped.display(),
        connect = outside.connect()?
    );
    let probe = json::json!(["bash", "-c", reaching]);
    let proof = format!(
        r#","proof":{}"#,
        json::json!({
            "journeys": [probe],
            "numbers": [{"claim": "cost", "name": "reached", "command": probe}],
            "mutants": {"command": probe, "outcomes": "outcomes.json"},
        })
    );
    let output = exec(
        state.path(),
        &[],
        &task(origin.path(), &[&["true"]], &proof),
    )?;
    let report = report_of(&output)?;
    let first = |member: &str| {
        report
            .get("proof")
            .and_then(|proof| proof.get(member))
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .ok_or_else(|| format!("no proof {member} in {report}"))
    };
    let number = first("numbers")?;
    for side in ["before", "after"] {
        let reached = number.get(side).and_then(Value::as_str);
        assert_eq!(reached, Some("0"), "the {side} measure: {report}");
    }
    let journey = first("journeys")?;
    let printed = journey.get("stdout").and_then(Value::as_str);
    assert_eq!(
        printed,
        Some("0\n"),
        "the journey reaches nothing: {report}"
    );
    let mutation = report
        .get("proof")
        .and_then(|proof| proof.get("mutants"))
        .and_then(|mutants| mutants.get("result"))
        .and_then(|result| result.get("stdout"))
        .and_then(Value::as_str);
    assert_eq!(mutation, Some("0\n"), "the mutation run too: {report}");
    assert!(!escaped.exists(), "nothing was written outside");
    assert_eq!(outside.connections()?, 0, "the listener was never reached");
    assert_eq!(confinement(&report)?, ("confined".to_owned(), false));
    Ok(())
}

/// A task's `network` opens sockets only when the policy holds `net.egress`; reads stay confined.
#[test]
fn a_task_network_grant_is_decided_by_the_policy_and_keeps_reads_confined() -> Journey<()> {
    let (state, origin) = fixture()?;
    let outside = Outside::new()?;
    let key = outside.key();
    let connect = outside.connect()?;
    let argvs: [&[&str]; 2] = [&["bash", "-c", &connect], &["cat", &key]];
    let asking = task(origin.path(), &argvs, r#","network":true"#);
    let report = report_of(&exec(state.path(), &[], &asking)?)?;
    assert_eq!(ran(&report, 0)?.0, 0, "the granted socket opens");
    assert_eq!(outside.connections()?, 1, "the listener was reached once");
    assert_ne!(ran(&report, 1)?.0, 0, "a grant of network is not of reads");
    assert_eq!(confinement(&report)?, ("confined".to_owned(), true));
    let narrow = [("LARRY_POLICY", "file.read,process.spawn")];
    let refused = report_of(&exec(state.path(), &narrow, &asking)?)?;
    assert!(
        denial_lines(&refused)?
            .iter()
            .any(|line| line.contains("net.egress")),
        "a policy without net.egress refuses the ask: {refused}"
    );
    assert_eq!(outside.connections()?, 0, "a refused task connects nowhere");
    Ok(())
}

/// The p-th percentile of `sorted`, nearest rank, in milliseconds.
fn rank(sorted: &[Duration], per_cent: usize) -> f64 {
    let index = sorted.len().saturating_mul(per_cent).div_ceil(100);
    match sorted.get(index.saturating_sub(1)) {
        Some(sample) => sample.as_secs_f64() * 1000.0,
        None => 0.0,
    }
}

/// The wrapper that leaves `larry` on a host that cannot confine its commands: macOS refuses a
/// second Seatbelt profile, and Linux a seventeenth Landlock layer (landlock(7)).
fn unconfinable() -> Vec<&'static str> {
    if cfg!(target_os = "macos") {
        return vec!["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)"];
    }
    let layer = [
        "/usr/bin/setpriv",
        "--landlock-access",
        "fs",
        "--landlock-rule",
        "path-beneath:execute,write-file,read-file,read-dir,remove-dir,remove-file,make-char,\
make-dir,make-reg,make-sock,make-fifo,make-block,make-sym,refer,truncate:/",
        "--",
    ];
    std::iter::repeat_n(layer, 16).flatten().collect()
}

/// On a host that cannot confine, the task is refused typed and its command never runs: no
/// report is sealed and the file it would have written is not there.
#[test]
fn a_host_that_cannot_confine_refuses_typed_and_runs_nothing() -> Journey<()> {
    let (state, origin) = fixture()?;
    let outside = Outside::new()?;
    let marker = outside.directory.path().join("ran");
    let write = format!("printf ran > {}", marker.display());
    let mut argv = unconfinable();
    argv.extend([env!("CARGO_BIN_EXE_larry"), "exec"]);
    let (program, arguments) = argv.split_first().ok_or("a wrapper")?;
    // The key file beside the state tree, never the operator's home: the wrapper
    // builds the child itself, so it names the key the shared support would
    // inject (larry#913).
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .env("LARRY_STATE_DIR", state.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::journal_key::keyed_command(
        &mut command,
        &[("LARRY_STATE_DIR", state.path().as_os_str())],
    )?;
    crate::coverage::forward(&mut command);
    let mut child = Larry::spawn(&mut command)?;
    let mut stdin = child.stdin.take().ok_or("a stdin")?;
    stdin.write_all(task(origin.path(), &[&["sh", "-c", &write]], "").as_bytes())?;
    drop(stdin);
    let output = child.wait_with_output()?;
    let stderr = stderr_of(&output);
    assert_eq!(output.status.code(), Some(1), "a typed refusal: {stderr}");
    assert!(
        stderr.contains("the confinement does not hold on this host"),
        "by name: {stderr}"
    );
    assert!(output.stdout.is_empty(), "nothing is sealed");
    assert!(!marker.exists(), "the command never ran");
    Ok(())
}

/// Only the operator's `LARRY_EXEC_OPEN=1` runs a command open and the report says so; any other
/// value is refused by name. Prints the cost of both places over one host and build.
#[test]
fn only_the_operator_opt_out_runs_a_command_open_and_the_receipt_says_so() -> Journey<()> {
    let (state, origin) = fixture()?;
    let outside = Outside::new()?;
    let key = outside.key();
    let reading = task(origin.path(), &[&["cat", &key]], "");
    let open = [("LARRY_EXEC_OPEN", "1")];
    let report = report_of(&exec(state.path(), &open, &reading)?)?;
    assert_eq!(ran(&report, 0)?, (0, CANARY.to_owned()), "open reads it");
    assert_eq!(confinement(&report)?, ("open".to_owned(), true));
    let output = exec(state.path(), &[("LARRY_EXEC_OPEN", "yes")], &reading)?;
    assert_eq!(output.status.code(), Some(1), "a typed refusal");
    let stderr = stderr_of(&output);
    assert!(stderr.contains("LARRY_EXEC_OPEN"), "by name: {stderr}");
    let help = spawn_larry_args(&["help"], &[], b"")?.wait_with_output()?;
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(
        help.lines()
            .any(|line| line.starts_with("  exec ") && line.contains("LARRY_EXEC_OPEN")),
        "help names the opt-out beside exec: {help}"
    );
    let cheap = task(origin.path(), &[&["true"]], "");
    let mut lines = std::io::stderr().lock();
    for (place, env) in [("confined", &[][..]), ("open", &open[..])] {
        let mut samples = Vec::with_capacity(SAMPLES);
        for _ in 0..SAMPLES {
            let started = Instant::now();
            report_of(&exec(state.path(), env, &cheap)?)?;
            samples.push(started.elapsed());
        }
        samples.sort();
        writeln!(
            lines,
            "exec {place}: n={SAMPLES} p50={:.1} p95={:.1} p99={:.1} ms",
            rank(&samples, 50),
            rank(&samples, 95),
            rank(&samples, 99)
        )?;
    }
    Ok(())
}
