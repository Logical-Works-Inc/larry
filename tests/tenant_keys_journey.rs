//! Two tenants on one state directory, key rotation by key id and a moved state
//! directory (larry#211): each tenant seals under its own key, verifies only its
//! own receipts, a rotated key verifies old receipts by key id and seals new
//! ones under the new id, and moving the directory keeps every tenant id.

use crate::coverage;
use crate::journal_key;
use crate::larry_cli;
use crate::larry_guard;
use crate::origin;
#[cfg(unix)]
use crate::sealed_report;

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

#[cfg(unix)]
use larry_cli::spawn_larry_args;
use larry_cli::stderr_of;
use larry_cli::stdin_feed::feed_stdin;
use larry_guard::Larry;
#[cfg(unix)]
use lgwks_std::json::Value;
#[cfg(unix)]
use lgwks_std::seeded::Seeded;
use origin::TempDir;
#[cfg(unix)]
use origin::fixture;
#[cfg(unix)]
use sealed_report::{denial_lines, flag_of, report_of};

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// A task document naming `repo`, `base` and the acceptance commands as raw JSON.
#[cfg(unix)]
fn task_json(repo: &Path, base: &str, acceptance: &str) -> String {
    format!(
        r#"{{"repo":"{}","base":"{}","acceptance":{}}}"#,
        repo.display(),
        base,
        acceptance
    )
}

/// Runs `larry exec` with `env` set, pipes `task` in and closes stdin.
#[cfg(unix)]
fn spawn_exec(env: &[(&str, &OsStr)], task: &str) -> Result<Larry, Box<dyn Error>> {
    spawn_larry_args(&["exec"], env, task.as_bytes())
}

/// Runs `larry exec` to its end with `task` on stdin and returns its output.
#[cfg(unix)]
fn run_exec(state: &Path, task: &str, timeout_ms: Option<u64>) -> Result<Output, Box<dyn Error>> {
    let timeout = timeout_ms.map(|ms| ms.to_string());
    let mut env: Vec<(&str, &OsStr)> = Vec::new();
    env.push(("LARRY_STATE_DIR", state.as_os_str()));
    if let Some(ref ms) = timeout {
        env.push(("LARRY_EXEC_TIMEOUT_MS", OsStr::new(ms)));
    }
    Ok(spawn_exec(&env, task)?.wait_with_output()?)
}

/// The member `key` of `value` as text.
#[cfg(unix)]
fn text_of<'a>(value: &'a Value, key: &str) -> Result<&'a str, Box<dyn Error>> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the report names {key}").into())
}

/// A refusal exits 1 with exactly one stderr line naming `needle`.
fn assert_refused(output: &Output, needle: &str) {
    let stderr = stderr_of(output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a refusal must exit 1; stderr: {stderr:?}"
    );
    assert_eq!(
        stderr.lines().count(),
        1,
        "a refusal must print exactly one stderr line, got {stderr:?}"
    );
    assert!(
        stderr.contains(needle),
        "stderr {stderr:?} must name {needle}"
    );
}

/// Runs `larry` with `args` in `state` as tenant `tenant`.
fn run_as(
    args: &[&str],
    state: &Path,
    tenant: &str,
    input: &[u8],
) -> Result<Output, Box<dyn Error>> {
    run_where(
        args,
        state.as_os_str(),
        &std::env::current_dir()?,
        tenant,
        input,
    )
}

/// Runs `larry` with `args` in `cwd`, naming the state directory `state_arg`.
/// A relative `state_arg` resolves in the child's directory, so one directory
/// is driven through its relative, absolute and symlink spellings (larry#211).
/// The key file derives from the canonical path, so every spelling of one
/// directory shares the one key a host would keep for it.
fn run_where(
    args: &[&str],
    state_arg: &OsStr,
    cwd: &Path,
    tenant: &str,
    input: &[u8],
) -> Result<Output, Box<dyn Error>> {
    use std::process::{Command, Stdio};

    let tenant = OsStr::new(tenant).to_owned();
    // One directory under any spelling takes the one key file beside its
    // canonical path. A path that is not there yet (a refusal must create
    // nothing) keys beside the path as named.
    let raw = cwd.join(state_arg);
    let canonical = match std::fs::canonicalize(&raw) {
        Ok(canonical) => canonical,
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => raw,
        Err(cause) => return Err(cause.into()),
    };
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .args(args)
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .env("LARRY_STATE_DIR", state_arg)
        .env("LARRY_TENANT", tenant.as_os_str())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(cwd);
    journal_key::keyed_command(&mut command, &[("LARRY_STATE_DIR", canonical.as_os_str())])?;
    coverage::forward(&mut command);
    let mut child = Larry::spawn(&mut command)?;
    // A refused tenant exits before it reads stdin, which the shared feed allows.
    feed_stdin(
        child.stdin.take().ok_or("the child keeps its stdin")?,
        input,
    )?;
    Ok(child.wait_with_output()?)
}

/// Runs `larry exec` in `state` as tenant `tenant`.
#[cfg(unix)]
fn exec_as(state: &Path, tenant: &str, task: &str) -> Result<Output, Box<dyn Error>> {
    run_as(&["exec"], state, tenant, task.as_bytes())
}

/// Runs `larry verify` in `state` as tenant `tenant`.
#[cfg(unix)]
fn verify_as(state: &Path, tenant: &str, report: &[u8]) -> Result<Output, Box<dyn Error>> {
    run_as(&["verify"], state, tenant, report)
}

/// The receipt's key id member as a number.
#[cfg(unix)]
fn key_id_of(report: &Value) -> Result<u64, Box<dyn Error>> {
    report
        .get("receipt")
        .and_then(|receipt| receipt.get("kid"))
        .and_then(Value::as_u64)
        .ok_or_else(|| "the receipt names its key id".into())
}

/// Provisions `tenant`'s policy and repository root in `state`: named tenants
/// start with no rows, so a journey names what its tenants may run.
#[cfg(unix)]
fn provision_as(state: &Path, tenant: &str, root: &Path) -> TestResult {
    lgwks_larry::executor::provision_tenant(
        |name| match name {
            "LARRY_STATE_DIR" => Some(state.to_string_lossy().into_owned()),
            "LARRY_TENANT" => Some(tenant.to_owned()),
            _ => None,
        },
        "file.read,file.write,process.spawn,model.invoke,model.command",
        &[root],
    )?;
    Ok(())
}

/// Two tenants on one state directory each verify only their own receipts.
#[cfg(unix)]
#[test]
fn sim_two_tenants_on_one_state_directory_verify_only_their_own() -> TestResult {
    let (state, origin) = fixture()?;
    provision_as(state.path(), "alpha", origin.path())?;
    provision_as(state.path(), "beta", origin.path())?;
    let task = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
    let alpha = exec_as(state.path(), "alpha", &task)?;
    assert_eq!(
        alpha.status.code(),
        Some(0),
        "alpha runs: {}",
        stderr_of(&alpha)
    );
    let beta = exec_as(state.path(), "beta", &task)?;
    assert_eq!(
        beta.status.code(),
        Some(0),
        "beta runs: {}",
        stderr_of(&beta)
    );
    let alpha_report = report_of(&alpha)?;
    let beta_report = report_of(&beta)?;
    assert_ne!(
        text_of(&alpha_report, "task_id")?,
        text_of(&beta_report, "task_id")?,
        "two tenants never share a run id"
    );
    let verified = verify_as(state.path(), "alpha", &alpha.stdout)?;
    assert_eq!(verified.status.code(), Some(0), "alpha verifies its own");
    let verified = verify_as(state.path(), "beta", &beta.stdout)?;
    assert_eq!(verified.status.code(), Some(0), "beta verifies its own");
    let refused = verify_as(state.path(), "beta", &alpha.stdout)?;
    assert_refused(&refused, "untrusted");
    let refused = verify_as(state.path(), "alpha", &beta.stdout)?;
    assert_refused(&refused, "untrusted");
    Ok(())
}

/// A rotated key verifies old receipts by key id and seals new ones under the new id.
#[cfg(unix)]
#[test]
fn a_rotated_key_verifies_old_receipts_by_key_id_and_seals_new_ones_under_the_new_id() -> TestResult
{
    let (state, origin) = fixture()?;
    let task = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
    let first = run_exec(state.path(), &task, None)?;
    assert_eq!(first.status.code(), Some(0), "the first run seals");
    let before = report_of(&first)?;
    let before_id = key_id_of(&before)?;
    let rotated = run_as(&["key", "rotate"], state.path(), "", b"")?;
    assert_eq!(
        rotated.status.code(),
        Some(0),
        "rotate seals nothing: {}",
        stderr_of(&rotated)
    );
    let second = run_exec(state.path(), &task, None)?;
    assert_eq!(second.status.code(), Some(0), "the second run seals");
    let after = report_of(&second)?;
    let after_id = key_id_of(&after)?;
    assert_ne!(before_id, after_id, "the new seal names the new key id");
    let old = verify_as(state.path(), "", &first.stdout)?;
    assert_eq!(old.status.code(), Some(0), "the old receipt still verifies");
    let new = verify_as(state.path(), "", &second.stdout)?;
    assert_eq!(new.status.code(), Some(0), "the new receipt verifies");
    Ok(())
}

/// A denied tenant seals its refusal and another tenant still runs: policy is
/// per tenant even when the ledger is shared.
#[cfg(unix)]
#[test]
fn a_denied_tenant_seals_its_refusal_and_another_still_runs() -> TestResult {
    let (state, origin) = fixture()?;
    provision_as(state.path(), "alpha", origin.path())?;
    provision_as(state.path(), "beta", origin.path())?;
    let task = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
    let mut env: Vec<(&str, &OsStr)> = vec![("LARRY_STATE_DIR", state.path().as_os_str())];
    env.push(("LARRY_TENANT", OsStr::new("alpha")));
    env.push(("LARRY_POLICY", OsStr::new("")));
    let denied = spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?;
    assert_eq!(denied.status.code(), Some(2), "a denied run seals rejected");
    let report = report_of(&denied)?;
    assert!(
        !flag_of(&report, "accepted")?,
        "the denied run is not accepted"
    );
    assert!(
        !denial_lines(&report)?.is_empty(),
        "the sealed report names its refusal"
    );
    let beta = exec_as(state.path(), "beta", &task)?;
    assert_eq!(beta.status.code(), Some(0), "the other tenant runs");
    assert!(flag_of(&report_of(&beta)?, "accepted")?, "and is accepted");
    Ok(())
}
/// Moving the state directory keeps every tenant id: the same keyed task maps to
/// the same run id after the move.
#[cfg(unix)]
#[test]
fn moving_the_state_directory_keeps_every_tenant_id() -> TestResult {
    let (state, origin) = fixture()?;
    let keyed = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["true"]],"idempotency_key":"move-keeps-tenant"}}"#,
        origin.path().display()
    );
    let first = run_exec(state.path(), &keyed, None)?;
    assert_eq!(first.status.code(), Some(0), "the keyed run seals");
    let before = text_of(&report_of(&first)?, "task_id")?.to_owned();
    let moved = state.path().with_extension("moved-state");
    fs::rename(state.path(), &moved)?;
    // The host key moves with the tree it keys: a host keeps one key for the
    // directory wherever it lives (larry#211), and the test's key file beside
    // the tree stands in for it.
    let from = journal_key::key_sidecar(state.path())?;
    let to = journal_key::key_sidecar(&moved)?;
    fs::rename(&from, &to)?;
    let second = run_as(&["exec"], &moved, "", keyed.as_bytes())?;
    assert_eq!(
        second.status.code(),
        Some(0),
        "the retry after the move seals"
    );
    let retried = report_of(&second)?;
    assert_eq!(
        text_of(&retried, "task_id")?,
        before,
        "the moved directory mints the same run id, so the retry answers from the kept report"
    );
    fs::remove_dir_all(&moved)?;
    Ok(())
}

/// The reserved UUIDs of RFC 9562 sections 5.9 and 5.10 as a person types
/// them, the max one in both cases the parser reads, and what each refusal says.
#[cfg(unix)]
const RESERVED: [(&str, &str); 3] = [
    ("00000000-0000-0000-0000-000000000000", "the nil UUID"),
    ("ffffffff-ffff-ffff-ffff-ffffffffffff", "the max UUID"),
    ("FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF", "the max UUID"),
];

/// Every entry under `directory` with its bytes, so a refusal that wrote
/// anything, anywhere in the state directory, is seen.
fn files_under(directory: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, Box<dyn Error>> {
    let mut found = BTreeMap::new();
    let mut waiting = vec![directory.to_path_buf()];
    while let Some(next) = waiting.pop() {
        for entry in fs::read_dir(&next)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                waiting.push(path.clone());
                found.insert(path, Vec::new());
            } else {
                let bytes = fs::read(&path)?;
                found.insert(path, bytes);
            }
        }
    }
    Ok(found)
}

/// A nil or max UUID names nobody (larry#480): every command that takes a
/// tenant refuses one with one typed line, on an empty state directory it
/// creates nothing, and on a directory two seeded tenants already use it
/// changes no byte and both still run.
#[cfg(unix)]
#[test]
fn a_nil_tenant_is_refused_at_every_door() -> TestResult {
    let (state, origin) = fixture()?;
    let task = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
    let mut seeded = Seeded::from_seed(0x0480);
    let tenants = [
        format!("first-{}", seeded.below(1_000_000)?),
        format!("second-{}", seeded.below(1_000_000)?),
    ];

    let empty = TempDir::new()?;
    for (name, said) in RESERVED {
        let keyed = run_as(&["serve", "key", name], empty.path(), "", b"")?;
        assert_refused(&keyed, said);
        let doors: [&[&str]; 3] = [&["exec"], &["key", "rotate"], &["route", "list"]];
        for args in doors {
            let refused = run_as(args, empty.path(), name, task.as_bytes())?;
            assert_refused(&refused, said);
        }
        let written = files_under(empty.path())?;
        assert!(
            written.is_empty(),
            "{name}: a refused tenant writes nothing: {:?}",
            written.keys()
        );
    }

    for tenant in &tenants {
        provision_as(state.path(), tenant, origin.path())?;
        let ran = exec_as(state.path(), tenant, &task)?;
        assert_eq!(ran.status.code(), Some(0), "{}", stderr_of(&ran));
    }
    let before = files_under(state.path())?;
    for (name, said) in RESERVED {
        let doors: [&[&str]; 5] = [
            &["exec"],
            &["key"],
            &["key", "rotate"],
            &["route", "list"],
            &["verify"],
        ];
        for args in doors {
            let refused = run_as(args, state.path(), name, task.as_bytes())?;
            assert_refused(&refused, said);
        }
        let keyed = run_as(&["serve", "key", name], state.path(), "", b"")?;
        assert_refused(&keyed, said);
    }
    assert!(
        files_under(state.path())? == before,
        "a refused tenant changes no byte of a used state directory"
    );
    for tenant in &tenants {
        let ran = exec_as(state.path(), tenant, &task)?;
        assert_eq!(ran.status.code(), Some(0), "{}", stderr_of(&ran));
    }
    Ok(())
}

/// `larry key` and `larry verify` on an empty state directory refuse without
/// creating the store or minting a secret.
#[test]
fn an_empty_state_directory_is_never_given_a_store_or_a_secret() -> TestResult {
    let empty = TempDir::new()?;
    let missing = empty.path().join("no-such-state");
    let key = run_as(&["key"], &missing, "", b"")?;
    assert_refused(&key, "state");
    assert!(
        !missing.exists(),
        "larry key creates no directory on an empty path"
    );
    let report = br#"{"task_id":"x"}"#;
    let verified = run_as(&["verify"], &missing, "", report)?;
    assert_refused(&verified, "state");
    assert!(
        !missing.exists(),
        "larry verify creates no directory on an empty path"
    );
    // A directory that is there and holds nothing is given nothing either.
    for (door, input) in [("key", &b""[..]), ("verify", &report[..])] {
        assert_refused(&run_as(&[door], empty.path(), "", input)?, "state");
        let written = files_under(empty.path())?;
        assert!(
            written.is_empty(),
            "larry {door} writes nothing into an empty state directory: {:?}",
            written.keys()
        );
    }
    Ok(())
}

/// Runs `larry exec` in `state` as `tenant` under the operator's confinement
/// opt-out, so a command can mark a file outside its tree and a refused run is
/// seen to have run nothing.
#[cfg(unix)]
fn exec_open_as(state: &Path, tenant: &str, task: &str) -> Result<Output, Box<dyn Error>> {
    let env = [
        ("LARRY_STATE_DIR", state.as_os_str()),
        ("LARRY_TENANT", OsStr::new(tenant)),
        ("LARRY_EXEC_OPEN", OsStr::new("1")),
    ];
    Ok(spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?)
}

/// A task keyed `key` whose command appends `word` to `marks` and then prints `bytes`
/// bytes, which its sealed report keeps.
#[cfg(unix)]
fn keyed_marking(repo: &Path, key: &str, marks: &Path, word: &str, bytes: u32) -> String {
    let script = format!(
        "echo {word} >> {}; head -c {bytes} /dev/zero",
        marks.display()
    );
    lgwks_std::json::json!({
        "repo": repo.to_string_lossy(),
        "base": "HEAD",
        "idempotency_key": key,
        "acceptance": [["sh", "-c", script]],
    })
    .to_string()
}

/// Sets `tenant`'s limit `word` with `larry limits`.
#[cfg(unix)]
fn limits_as(state: &Path, tenant: &str, word: &str) -> TestResult {
    let output = run_as(&["limits", word], state, tenant, b"")?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{tenant} {word}: {}",
        stderr_of(&output)
    );
    Ok(())
}

/// A tenant at its row or byte quota is refused typed before anything runs, its kept
/// record still answers a retry, another tenant on the same state directory runs, and a
/// raised quota admits again (larry#781; the IETF idempotency-key draft lets a server
/// bound how long and how much it keeps, CWE-770).
#[cfg(unix)]
#[test]
fn a_tenant_at_its_report_quota_is_refused_and_the_others_run() -> TestResult {
    let (state, origin) = fixture()?;
    let (state, repo) = (state.path(), origin.path());
    let scratch = TempDir::new()?;
    let marks = scratch.path().join("marks");
    provision_as(state, "alpha", repo)?;
    provision_as(state, "beta", repo)?;
    limits_as(state, "alpha", "report_rows=1")?;

    let first = keyed_marking(repo, "first", &marks, "alpha", 1);
    let ran = exec_open_as(state, "alpha", &first)?;
    assert_eq!(ran.status.code(), Some(0), "{}", stderr_of(&ran));
    let second = keyed_marking(repo, "second", &marks, "alpha-again", 1);
    assert_refused(&exec_open_as(state, "alpha", &second)?, "report_rows");
    let replayed = exec_open_as(state, "alpha", &first)?;
    assert_eq!(
        replayed.status.code(),
        Some(0),
        "a kept record answers at quota: {}",
        stderr_of(&replayed)
    );
    assert_eq!(replayed.stdout, ran.stdout, "the retry is the kept report");

    let beta = keyed_marking(repo, "first", &marks, "beta", 2_000_000);
    limits_as(state, "beta", "report_mib=1")?;
    let ran = exec_open_as(state, "beta", &beta)?;
    assert_eq!(ran.status.code(), Some(0), "{}", stderr_of(&ran));
    let over = keyed_marking(repo, "second", &marks, "beta-again", 1);
    assert_refused(&exec_open_as(state, "beta", &over)?, "report_mib");
    assert_eq!(
        fs::read_to_string(&marks)?,
        "alpha\nbeta\n",
        "a refused run ran no command, and each tenant's first ran once"
    );

    limits_as(state, "alpha", "report_rows=2")?;
    let raised = exec_open_as(state, "alpha", &second)?;
    assert_eq!(raised.status.code(), Some(0), "{}", stderr_of(&raised));
    Ok(())
}

/// One directory through relative, absolute and symlink paths is one tenant:
/// the same keyed task maps to the same run id, the same key verifies it, and
/// a root provisioned through one spelling authorizes the other two (larry#211).
#[cfg(unix)]
#[test]
fn one_dir_through_relative_absolute_and_symlink_paths_is_one_tenant() -> TestResult {
    let (_fstate, origin) = fixture()?;
    let parent = TempDir::new()?;
    let state = parent.path().join("state");
    std::fs::create_dir_all(&state)?;
    let link = parent.path().join("link");
    crate::os_names::symlink(&state, &link)?;
    // The root is provisioned once, through the absolute spelling.
    lgwks_larry::executor::provision_tenant(
        |name| match name {
            "LARRY_STATE_DIR" => Some(state.to_string_lossy().into_owned()),
            _ => None,
        },
        "file.read,file.write,process.spawn,model.invoke,model.command",
        &[origin.path()],
    )?;
    let keyed = format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["true"]],"idempotency_key":"one-dir-one-tenant"}}"#,
        origin.path().display()
    );
    let relative = run_where(
        &["exec"],
        OsStr::new("state"),
        parent.path(),
        "",
        keyed.as_bytes(),
    )?;
    assert_eq!(
        relative.status.code(),
        Some(0),
        "the relative path runs: {}",
        stderr_of(&relative)
    );
    let first = text_of(&report_of(&relative)?, "task_id")?.to_owned();
    let absolute = run_as(&["exec"], &state, "", keyed.as_bytes())?;
    assert_eq!(
        absolute.status.code(),
        Some(0),
        "the absolute path runs: {}",
        stderr_of(&absolute)
    );
    let through_link = run_as(&["exec"], &link, "", keyed.as_bytes())?;
    assert_eq!(
        through_link.status.code(),
        Some(0),
        "the symlink runs: {}",
        stderr_of(&through_link)
    );
    for (name, output) in [("absolute", &absolute), ("symlink", &through_link)] {
        assert_eq!(
            text_of(&report_of(output)?, "task_id")?,
            first,
            "{name}: the same keyed task is the same run, so the retry answers from the kept report"
        );
    }
    let mut keys = Vec::with_capacity(3);
    for (name, spelling, cwd) in [
        ("relative", OsStr::new("state"), parent.path()),
        ("absolute", state.as_os_str(), parent.path()),
        ("symlink", link.as_os_str(), parent.path()),
    ] {
        let printed = run_where(&["key"], spelling, cwd, "", b"")?;
        assert_eq!(
            printed.status.code(),
            Some(0),
            "{name}: the key reads: {}",
            stderr_of(&printed)
        );
        keys.push(
            String::from_utf8_lossy(&printed.stdout)
                .trim_end()
                .to_owned(),
        );
    }
    let first_key = keys.first().ok_or("three spellings print three keys")?;
    assert_eq!(first_key.len(), 64, "a key is 64 hex characters");
    assert!(
        keys.iter().all(|key| key == first_key),
        "one directory holds one key whatever the spelling"
    );
    Ok(())
}
