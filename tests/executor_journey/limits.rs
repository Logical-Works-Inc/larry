//! The limits journey of `larry exec` (larry#499, ADR 0181): a 10 GiB write, a 10 GiB
//! allocation and a fork bomb each end refused, the host takes the next task, and the run's
//! peak memory is printed. Where the user manager delegates a cgroup (`systemd-run --scope -p
//! Delegate=yes`), the run is made inside one and every refusal is named in the report; where
//! it delegates none, the report says so. A real fork bomb runs only inside a cgroup. Sources:
//! setrlimit(2); cgroup-v2.rst `memory.events` and `pids.events`; CWE-400 and CWE-770.

use std::error::Error;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::process::{Command, Stdio};

use lgwks_std::json::{self, Value, json};

use crate::exec_cli::{
    TempDir, TestResult, fixture, flag_of, report_of, result_at, spawn_larry_args, task_json,
    text_of,
};
use crate::larry_guard::Larry;

/// `systemd-run`'s words for a scope of its own with the controllers delegated.
const SCOPE: [&str; 5] = ["--user", "--scope", "--quiet", "-p", "Delegate=yes"];

/// Bytes in one MiB.
const MIB: u64 = 1_048_576;

/// Reads the peak (Linux) or the present (elsewhere) resident set of the `larry` that
/// started the command, with no fork.
const LARRY_RSS: &str = if cfg!(target_os = "linux") {
    "exec cat /proc/$PPID/status"
} else {
    "exec ps -o rss= -p $PPID"
};

/// The user manager's runtime directory when it grants this user a delegated scope.
fn delegation() -> Result<Option<String>, Box<dyn Error>> {
    if !cfg!(target_os = "linux") {
        return Ok(None);
    }
    let runtime = format!("/run/user/{}", fs::metadata("/proc/self")?.uid());
    let probe = Command::new("systemd-run")
        .args(SCOPE)
        .arg("true")
        .env("XDG_RUNTIME_DIR", &runtime)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match probe {
        Ok(status) => Ok(status.success().then_some(runtime)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// One tenant's state and origin, and how this host runs `larry` over them.
struct Host {
    /// The state directory.
    state: TempDir,
    /// The repository every task names.
    origin: TempDir,
    /// The runtime directory of the delegating user manager, where there is one.
    delegated: Option<String>,
}

impl Host {
    /// A fresh fixture on this host.
    fn new() -> Result<Self, Box<dyn Error>> {
        let (state, origin) = fixture()?;
        Ok(Self {
            state,
            origin,
            delegated: delegation()?,
        })
    }

    /// Sets the tenant's row with `larry limits`.
    fn limits(&self, words: &[&str]) -> TestResult {
        let args = [&["limits"], words].concat();
        let env = [("LARRY_STATE_DIR", self.state.path().as_os_str())];
        let output = spawn_larry_args(&args, &env, b"")?.wait_with_output()?;
        assert!(
            output.status.success(),
            "larry limits {words:?}: {output:?}"
        );
        let row = json::from_str::<Value>(&String::from_utf8(output.stdout)?)?;
        for word in words {
            let (name, value) = word.split_once('=').ok_or("a name=value word")?;
            assert_eq!(
                row.get(name).and_then(Value::as_u64),
                Some(value.parse()?),
                "the row holds {word}"
            );
        }
        Ok(())
    }

    /// Runs `larry exec` over the acceptance `commands`, inside a delegated scope where the
    /// host grants one, and returns the sealed report.
    fn exec(&self, commands: &[&[&str]]) -> Result<Value, Box<dyn Error>> {
        let acceptance = json::to_string(&commands)?;
        self.submit(&task_json(self.origin.path(), "HEAD", &acceptance), true)
    }

    /// Runs `larry exec` over the task document `task` and returns the sealed report. `open`
    /// is the operator's opt out of confinement (larry#498): the hostile journeys take it,
    /// because they write beside the tree and read the `larry` that runs them, so that the
    /// limits alone stand between the command and the host.
    fn submit(&self, task: &str, open: bool) -> Result<Value, Box<dyn Error>> {
        let mut command = match self.delegated {
            Some(ref runtime) => {
                let mut scoped = Command::new("systemd-run");
                scoped
                    .args(SCOPE)
                    .arg(env!("CARGO_BIN_EXE_larry"))
                    .env_clear()
                    .env("XDG_RUNTIME_DIR", runtime);
                scoped
            }
            None => {
                let mut open = Command::new(env!("CARGO_BIN_EXE_larry"));
                open.env_clear();
                open
            }
        };
        command
            .arg("exec")
            .env("PATH", std::env::var("PATH")?)
            .env("LARRY_STATE_DIR", self.state.path())
            .env("LARRY_EXEC_TIMEOUT_MS", "60000");
        crate::coverage::forward(&mut command);
        crate::journal_key::keyed_command(
            &mut command,
            &[("LARRY_STATE_DIR", self.state.path().as_os_str())],
        )?;
        if open {
            command.env("LARRY_EXEC_OPEN", "1");
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = Larry::spawn(&mut command)?;
        child
            .stdin
            .take()
            .ok_or("the child's standard input")?
            .write_all(task.as_bytes())?;
        report_of(&child.wait_with_output()?)
    }

    /// Runs one hostile command, then reads the `larry` that ran it, shows both, proves the
    /// same state takes the next task and returns the hostile run's report.
    fn abuse(&self, name: &str, argv: &[&str]) -> Result<Value, Box<dyn Error>> {
        let report = self.exec(&[argv, &["sh", "-c", LARRY_RSS]])?;
        assert!(
            !flag_of(&report, "accepted")?,
            "{name} is never accepted: {report:?}"
        );
        let refused = result_at(&report, 0)?;
        let larry = text_of(result_at(&report, 1)?, "stdout")?;
        let resident = match larry.lines().find(|line| line.starts_with("VmHWM:")) {
            Some(peak) => peak,
            None => larry.trim(),
        };
        assert!(!resident.is_empty(), "{name}: larry's memory was read");
        let limits = refused.get("limits").ok_or("the result names its limits")?;
        let shown = json::to_string(limits)?;
        writeln!(
            io::stdout().lock(),
            "larry#499 {name}: larry {resident}; command {shown}"
        )?;
        let next = self.exec(&[&["true"]])?;
        assert!(flag_of(&next, "accepted")?, "after {name}: {next:?}");
        Ok(report)
    }

    /// Asserts the first command's report names exactly `passed`, and its cgroup is this
    /// host's: a delegated one that left nothing behind, or the reason there is none.
    fn named(&self, report: &Value, passed: &[&str]) -> TestResult {
        let limits = result_at(report, 0)?
            .get("limits")
            .ok_or("the result names its limits")?;
        assert_eq!(limits.get("exceeded"), Some(&json!(passed)), "{limits:?}");
        let cgroup = limits.get("cgroup").ok_or("the result names its cgroup")?;
        let state = text_of(cgroup, "state")?;
        match (self.delegated.is_some(), cfg!(target_os = "linux")) {
            (true, _) => {
                assert_eq!(state, "applied", "{cgroup:?}");
                assert_eq!(cgroup.get("left"), Some(&Value::Null), "{cgroup:?}");
            }
            (false, true) => {
                assert_eq!(state, "not_delegated", "{cgroup:?}");
                assert!(!text_of(cgroup, "reason")?.is_empty());
            }
            (false, false) => assert_eq!(state, "unsupported", "{cgroup:?}"),
        }
        Ok(())
    }
}

/// The count `member` of the first command's cgroup.
fn counted(report: &Value, member: &str) -> Result<u64, Box<dyn Error>> {
    result_at(report, 0)?
        .get("limits")
        .and_then(|limits| limits.get("cgroup"))
        .and_then(|cgroup| cgroup.get(member))
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("the cgroup counts no {member}: {report:?}").into())
}

#[test]
fn a_ten_gib_write_stops_at_the_file_size_limit_and_is_named() -> TestResult {
    let host = Host::new()?;
    host.limits(&["file_size_mib=64"])?;
    let scratch = TempDir::new()?;
    let big = scratch.join("big");
    let of = format!("of={}", big.display());
    let argv = ["dd", "if=/dev/zero", &of, "bs=1048576", "count=10240"];
    let report = host.abuse("a 10 GiB write", &argv)?;
    host.named(&report, &["file_size_mib"])?;
    assert_eq!(
        result_at(&report, 0)?.get("exit_code"),
        Some(&Value::Null),
        "the kernel's signal ended it"
    );
    assert_eq!(
        fs::metadata(&big)?.len(),
        64_u64.saturating_mul(MIB),
        "not one byte past"
    );
    Ok(())
}

/// Only Linux: macOS takes no address space limit and has no cgroup (named in the report),
/// so a 10 GiB allocation there would be the host's to survive.
#[cfg(target_os = "linux")]
#[test]
fn a_ten_gib_allocation_ends_under_the_memory_limit() -> TestResult {
    let host = Host::new()?;
    if host.delegated.is_some() {
        // Room for the address space, so the cgroup is what stops the pages being used.
        host.limits(&["address_space_mib=32768", "memory_mib=256"])?;
    }
    let argv = [
        "dd",
        "if=/dev/zero",
        "of=/dev/null",
        "bs=10737418240",
        "count=1",
    ];
    let report = host.abuse("a 10 GiB allocation", &argv)?;
    if host.delegated.is_some() {
        host.named(&report, &["memory_mib"])?;
        assert!(counted(&report, "oom_kills")? >= 1);
        let peak = counted(&report, "memory_peak_bytes")?;
        assert!(
            peak <= 256_u64.saturating_mul(MIB),
            "the command peaked at {peak} bytes"
        );
    } else {
        // The shipped 8 GiB address space refuses the allocation itself.
        host.named(&report, &[])?;
    }
    Ok(())
}

/// An acceptance command and a proof command, confined as every command is by default, run
/// under the tenant's row and name the limit they passed (larry#499, larry#498, larry#701;
/// setrlimit(2) `RLIMIT_FSIZE`, CWE-770). Each writes in its own tree, the one place a
/// confined command may.
#[test]
fn a_proof_command_runs_under_the_tenant_limits() -> TestResult {
    let host = Host::new()?;
    host.limits(&["file_size_mib=1"])?;
    let write = ["dd", "if=/dev/zero", "of=big", "bs=1048576", "count=2"];
    let task = json!({
        "repo": host.origin.path().display().to_string(),
        "base": "HEAD",
        "acceptance": [["dd", "if=/dev/zero", "of=held", "bs=1048576", "count=2"]],
        "proof": {"journeys": [write, ["wc", "-c", "big"]]},
    });
    let report = host.submit(&json::to_string(&task)?, false)?;
    let accepted = result_at(&report, 0)?
        .get("limits")
        .and_then(|limits| limits.get("exceeded"));
    assert_eq!(accepted, Some(&json!(["file_size_mib"])), "{report:?}");
    let journeys = report
        .get("proof")
        .and_then(|proof| proof.get("journeys"))
        .and_then(Value::as_array)
        .ok_or("the report keeps the journeys' results")?;
    let [ref wrote, ref counted] = *journeys.as_slice() else {
        return Err(format!("two journeys ran: {journeys:?}").into());
    };
    let passed = wrote
        .get("limits")
        .and_then(|limits| limits.get("exceeded"));
    assert_eq!(passed, Some(&json!(["file_size_mib"])), "{wrote:?}");
    let size = text_of(counted, "stdout")?;
    assert_eq!(
        size.split_whitespace().next(),
        Some("1048576"),
        "not one byte past: {size}"
    );
    Ok(())
}

#[test]
fn a_fork_bomb_ends_at_the_task_limit() -> TestResult {
    let host = Host::new()?;
    if host.delegated.is_some() {
        host.limits(&["tasks=64"])?;
        // The leader stays two seconds without forking and exits 0, so only the limit the
        // bomb passed keeps the run from being accepted.
        let bomb = "bomb() { bomb | bomb & }; bomb; exec sleep 2";
        let report = host.abuse("a fork bomb", &["/bin/dash", "-c", bomb])?;
        host.named(&report, &["tasks"])?;
        assert!(counted(&report, "refused_tasks")? >= 1);
    } else if fs::metadata(host.state.path())?.uid() != 0 {
        // Outside a cgroup only one bounded fork is tried, never a bomb: the processes limit
        // refuses it. The kernel exempts root from that limit.
        host.limits(&["processes=1"])?;
        let report = host.abuse("one fork", &["/bin/dash", "-c", "true & wait"])?;
        host.named(&report, &[])?;
    }
    Ok(())
}
