//! The shared drivers of the Harbor journeys (larry#87): starting the shipped
//! `larry` child, verifying a report offline, writing a Harbor task directory,
//! running its verifier and ranking timing samples.

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;

use lgwks_std::json::{self, Value};

use crate::coverage::forward;
use crate::larry_cli::{spawn_larry_args, stderr_of};

/// What every helper here returns.
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The task's verifier, as Harbor runs it after the agent: reward 1 when the
/// working directory holds `hello.txt` with exactly `hello`.
const TEST_SH: &str = "#!/bin/sh\nmkdir -p \"$LOGS/verifier\"\nif [ \"$(cat \"$WORKDIR/hello.txt\" 2>/dev/null)\" = hello ]; then echo 1 > \"$LOGS/verifier/reward.txt\"; else echo 0 > \"$LOGS/verifier/reward.txt\"; fi\n";

/// Verifies `report` offline under the key `larry key` prints for `state`; returns
/// the exit code and the printed verdict.
pub(crate) fn verify(state: &Path, report: &Value) -> TestResult<(Option<i32>, Value)> {
    let state_env = [("LARRY_STATE_DIR", state.as_os_str())];
    let key_out = spawn_larry_args(&["key"], &state_env, b"")?.wait_with_output()?;
    if key_out.status.code() != Some(0) {
        return Err(format!("larry key refused: {}", stderr_of(&key_out)).into());
    }
    let trusted = OsString::from(String::from_utf8(key_out.stdout)?.trim_end());
    let out = spawn_larry_args(
        &["verify"],
        &[("LARRY_RECEIPT_KEY", trusted.as_os_str())],
        report.to_string().as_bytes(),
    )?
    .wait_with_output()?;
    let verdict = match json::from_slice::<Value>(&out.stdout) {
        Ok(verdict) => verdict,
        Err(_) => Value::Null,
    };
    Ok((out.status.code(), verdict))
}

/// Writes a Harbor task directory under `root` and returns its instruction.
pub(crate) fn harbor_task(root: &Path) -> TestResult<String> {
    let instruction = "Create a file named hello.txt in the working directory containing exactly the word hello.\n";
    fs::create_dir_all(root.join("tests"))?;
    fs::create_dir_all(root.join("environment"))?;
    fs::write(root.join("instruction.md"), instruction)?;
    fs::write(
        root.join("task.toml"),
        "version = \"1.0\"\n\n[verifier]\ntimeout_sec = 60.0\n\n[agent]\ntimeout_sec = 600.0\n",
    )?;
    fs::write(
        root.join("environment").join("Dockerfile"),
        "FROM ubuntu:24.04\nWORKDIR /app\n",
    )?;
    fs::write(root.join("tests").join("test.sh"), TEST_SH)?;
    Ok(fs::read_to_string(root.join("instruction.md"))?)
}

/// Runs the task's verifier against `work` and returns the reward it wrote.
pub(crate) fn reward(task: &Path, work: &Path, logs: &Path) -> TestResult<String> {
    let mut verifier = Command::new("sh");
    verifier
        .arg(task.join("tests").join("test.sh"))
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .env("WORKDIR", work)
        .env("LOGS", logs);
    forward(&mut verifier);
    let status = verifier.status()?;
    assert!(status.success(), "the verifier runs");
    let written = fs::read_to_string(logs.join("verifier").join("reward.txt"))?;
    Ok(written.trim().to_owned())
}

/// The sample at rank `per_cent` of the sorted microsecond samples.
pub(crate) fn rank(sorted: &[u128], per_cent: usize) -> TestResult<u128> {
    let at = sorted.len().saturating_mul(per_cent).div_ceil(100);
    Ok(*sorted.get(at.saturating_sub(1)).ok_or("no samples")?)
}
