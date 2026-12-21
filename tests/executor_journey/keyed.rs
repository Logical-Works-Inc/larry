//! The keyed journal through the shipped `larry exec` (larry#487): a run journal
//! rewritten by a writer of the state directory is set aside as refused, one left
//! by the build before the key is recovered once, and a key that directory
//! reaches, or that others read, is refused before anything runs.
//!
//! Source: CWE-354 (a chain with no key is recomputed by whoever rewrites it),
//! CWE-345, and RFC 2104 (the key stays with the verifier). The key derivation
//! below is written from ADR 0193, so it is an oracle beside the product's.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use lgwks_larry::runtime::journal::{Journal, JournalKey};
use lgwks_runtime::kernel::journal::RecordJournal;

use crate::exec_cli::deadline::await_fifo_writer;
use crate::exec_cli::{
    TempDir, TestResult, assert_refused, fixture, make_fifo, report_of, result_at,
    spawn_larry_args, task_json, text_of,
};
use crate::journals;

/// The state directory, the host key file and the operator's opt-out (larry#498): a journey
/// whose command writes outside its workspace runs under all three.
pub(crate) fn open_env<'env>(
    state: &'env Path,
    key: &'env Path,
) -> [(&'static str, &'env OsStr); 3] {
    [
        ("LARRY_STATE_DIR", state.as_os_str()),
        ("LARRY_JOURNAL_KEY_FILE", key.as_os_str()),
        ("LARRY_EXEC_OPEN", OsStr::new("1")),
    ]
}

/// The byte every one of the host key's 32 bytes is.
const KEY_BYTE: u8 = 0x4a;

/// Writes `text` to a new file at `path` that only its owner reads.
fn write_owner_only(path: &Path, text: &str) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(text.as_bytes())
}

/// Writes the host key these journeys hand `larry`, as the 64 hex digits it reads.
pub(crate) fn write_key(path: &Path) -> io::Result<()> {
    write_owner_only(path, &format!("{KEY_BYTE:02x}").repeat(32))
}

/// The key `larry` tags the journal at `path` under, when [`write_key`]'s file is its host key.
pub(crate) fn journal_key(path: &Path) -> io::Result<JournalKey> {
    let task = path.file_stem().ok_or(io::ErrorKind::InvalidInput)?;
    let domain: &[u8] = b"larry.journal.key.v1\0";
    let message = [domain, task.as_encoded_bytes()].concat();
    let derived = lgwks_std::hash::keyed(&[KEY_BYTE; 32], &message);
    Ok(JournalKey::new(*derived.as_bytes()))
}

/// Starts `task`, kills `larry` once its command blocks on the pipe at `hold`, and returns
/// the journal the dead run left under `state`.
fn killed_run(
    task: &str,
    hold: &Path,
    state: &Path,
    env: &[(&str, &OsStr)],
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let mut child = spawn_larry_args(&["exec"], env, task.as_bytes())?;
    let _hold = await_fifo_writer(hold)?;
    child.kill()?;
    child.wait()?;
    Ok(journals(state, "journal")?
        .pop()
        .ok_or("the killed task leaves a journal")?)
}

#[test]
fn a_journal_rewritten_in_the_state_directory_is_set_aside_and_never_replayed() -> TestResult {
    let (state, origin) = fixture()?;
    let scratch = TempDir::new()?;
    let hold = scratch.path().join("hold");
    let marker = scratch.path().join("ran");
    let key = scratch.path().join("journal.key");
    write_key(&key)?;
    make_fifo(&hold)?;
    let env = open_env(state.path(), &key);
    let held = format!(
        r#"[["sh","-c","echo ran >> {}; cat < {}"]]"#,
        marker.display(),
        hold.display()
    );
    let journal = killed_run(
        &task_json(origin.path(), "HEAD", &held),
        &hold,
        state.path(),
        &env,
    )?;

    // The positive control: untouched, it opens under the key its task derives.
    let entries = Journal::open(&journal, 4096, &journal_key(&journal)?)?.len();
    assert!(entries >= 3, "the dead run recorded {entries} entries");
    // A writer of the state directory takes one record out of the middle and has
    // the estate store chain what is left, which it does without complaint.
    let held = records(&journal)?;
    let without: Vec<Vec<u8>> = held
        .iter()
        .take(1)
        .chain(held.iter().skip(2))
        .cloned()
        .collect();
    fs::remove_file(&journal)?;
    chained(&journal, &without)?;

    let next = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
    report_of(&spawn_larry_args(&["exec"], &env, next.as_bytes())?.wait_with_output()?)?;
    assert!(
        journals(state.path(), "refused")?.is_empty(),
        "the rewritten journal's evidence is the store's row, not a file"
    );
    let task = journal
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or("the journal names its task")?;
    let (kind, _bytes) =
        crate::evidence(state.path(), task)?.ok_or("the rewritten journal is kept")?;
    assert_eq!(
        kind, 1,
        "the rewritten journal is set aside as refused evidence"
    );
    assert!(
        journals(state.path(), "recovered")?.is_empty(),
        "and is never recovered as this run's history"
    );
    assert_eq!(fs::read_to_string(&marker)?, "ran\n", "nothing runs again");
    Ok(())
}

/// The records the estate store holds at `path`.
fn records(path: &Path) -> Result<Vec<Vec<u8>>, Box<dyn std::error::Error>> {
    let mut held = Vec::new();
    for item in RecordJournal::<Vec<u8>>::open(path)?.replay()? {
        held.push(item?.record().clone());
    }
    Ok(held)
}

/// A new journal at `path` chaining `held`, as any writer of the directory can.
fn chained(path: &Path, held: &[Vec<u8>]) -> TestResult {
    let mut store = RecordJournal::<Vec<u8>>::open(path)?;
    let tail = store.tail();
    store.compare_and_append_all(tail, held)?;
    Ok(())
}

/// The marks beside the key file that say a state directory has been adopted.
fn marks(keys: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(keys)? {
        let entry = entry?;
        if entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"journal.key.adopted.")
        {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// An upgrade: the journal a killed run of the build before the key left is recovered by the
/// first run of this one, and the same bytes put back later are refused.
#[test]
fn a_journal_from_before_the_key_is_recovered_once_and_refused_after() -> TestResult {
    let (state, origin) = fixture()?;
    let scratch = TempDir::new()?;
    let hold = scratch.path().join("hold");
    let key = scratch.path().join("journal.key");
    write_key(&key)?;
    make_fifo(&hold)?;
    let env = open_env(state.path(), &key);
    let held = format!(r#"[["sh","-c","cat < {}"]]"#, hold.display());
    let journal = killed_run(
        &task_json(origin.path(), "HEAD", &held),
        &hold,
        state.path(),
        &env,
    )?;
    // What the build before the key left: each entry alone, and no mark beside any key.
    let mut old = Vec::new();
    for record in records(&journal)? {
        let entry = record
            .get(1..record.len().saturating_sub(32))
            .ok_or("the record is shorter than its tag")?;
        old.push(entry.to_vec());
    }
    fs::remove_file(&journal)?;
    chained(&journal, &old)?;
    for mark in marks(scratch.path())? {
        fs::remove_file(mark)?;
    }

    let task = journal
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or("the journal names its task")?;
    let next = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
    report_of(&spawn_larry_args(&["exec"], &env, next.as_bytes())?.wait_with_output()?)?;
    assert!(
        journals(state.path(), "recovered")?.is_empty(),
        "the old journal's evidence is the store's row, not a file"
    );
    let (kind, _bytes) = crate::evidence(state.path(), task)?.ok_or("the old journal restores")?;
    assert_eq!(kind, 0, "the old journal restores on the first run");
    assert!(journals(state.path(), "refused")?.is_empty());
    assert_eq!(
        marks(scratch.path())?.len(),
        1,
        "the state directory is marked adopted"
    );

    // The same unkeyed bytes, put back by a writer of the state directory.
    crate::forget_evidence(state.path(), task)?;
    chained(&journal, &old)?;
    report_of(&spawn_larry_args(&["exec"], &env, next.as_bytes())?.wait_with_output()?)?;
    assert!(
        journals(state.path(), "refused")?.is_empty(),
        "the unkeyed journal's evidence is the store's row, not a file"
    );
    let (kind, _bytes) =
        crate::evidence(state.path(), task)?.ok_or("the unkeyed journal is kept")?;
    assert_eq!(kind, 1, "an unkeyed journal is no longer an old one");
    assert!(journals(state.path(), "recovered")?.is_empty());
    Ok(())
}

#[test]
fn a_journal_key_the_state_directory_reaches_or_others_read_is_refused() -> TestResult {
    let (state, origin) = fixture()?;
    let scratch = TempDir::new()?;
    let marker = scratch.path().join("ran");
    let command = format!(r#"[["touch","{}"]]"#, marker.display());
    let task = task_json(origin.path(), "HEAD", &command);

    let inside = state.path().join("journal.key");
    write_key(&inside)?;
    let shared = scratch.path().join("shared.key");
    write_key(&shared)?;
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o640))?;
    let garbled = scratch.path().join("garbled.key");
    write_owner_only(&garbled, "not a key")?;
    let good = scratch.path().join("good.key");
    write_key(&good)?;
    let linked = scratch.path().join("linked.key");
    symlink(&good, &linked)?;
    let relative = Path::new("journal.key");

    for (key, said) in [
        (inside.as_path(), "inside the state directory"),
        (relative, "not an absolute path"),
        (shared.as_path(), "readable by other users"),
        (garbled.as_path(), "64 hex digits"),
        (linked.as_path(), "not a plain file"),
    ] {
        let env = open_env(state.path(), key);
        let output = spawn_larry_args(&["exec"], &env, task.as_bytes())?.wait_with_output()?;
        assert_refused(&output, said);
        assert!(!marker.exists(), "{said}: the command never ran");
    }
    Ok(())
}

#[test]
fn a_first_run_makes_one_owner_only_key_under_the_home_and_keeps_it() -> TestResult {
    let (state, origin) = fixture()?;
    let home = TempDir::new()?;
    let env: [(&str, &OsStr); 2] = [
        ("LARRY_STATE_DIR", state.path().as_os_str()),
        ("HOME", home.path().as_os_str()),
    ];
    let task = task_json(origin.path(), "HEAD", r#"[["true"]]"#);
    let key = home.path().join(".config/larry/journal.key");
    report_of(&spawn_home(&env, task.as_bytes())?)?;
    let made = fs::read_to_string(&key)?;
    assert_eq!(made.len(), 64, "32 bytes as hex digits");
    assert_eq!(
        fs::metadata(&key)?.permissions().mode() & 0o777,
        0o600,
        "only its owner reads the key"
    );
    report_of(&spawn_home(&env, task.as_bytes())?)?;
    assert_eq!(fs::read_to_string(&key)?, made, "a later run keeps the key");
    let keys = home.path().join(".config/larry");
    assert_eq!(marks(&keys)?.len(), 1, "its state directory is marked once");
    let beside = fs::read_dir(&keys)?.count();
    assert_eq!(
        beside, 2,
        "the key and the mark, with no part file left beside them"
    );

    // The other writer of a run's files is its command: confined, it cannot read the key
    // either (larry#498), so the key is held by neither.
    let read = format!(r#"[["cat","{}"]]"#, key.display());
    let reading = task_json(origin.path(), "HEAD", &read);
    let output = spawn_home(&env, reading.as_bytes())?;
    let report = report_of(&output)?;
    assert_eq!(output.status.code(), Some(2), "the refused read rejects");
    let shown = text_of(result_at(&report, 0)?, "stdout")?;
    assert!(!shown.contains(&made), "no key byte reaches the report");
    Ok(())
}

/// Runs `larry exec` with exactly `env` and `task` on stdin, naming no journal
/// key file of its own: the one test that proves the HOME fallback mints the
/// key under the home directory must not go through the key-injecting builder.
/// Its HOME is a temp guard, never the operator's real home (larry#913).
fn spawn_home(env: &[(&str, &OsStr)], task: &[u8]) -> Result<Output, Box<dyn std::error::Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_larry"));
    command
        .arg("exec")
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::coverage::forward(&mut command);
    let mut child = command.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        // A refused input may exit before it reads stdin; the broken pipe is the refusal itself.
        match stdin.write_all(task) {
            Ok(()) => {}
            Err(cause) if cause.kind() == std::io::ErrorKind::BrokenPipe => {}
            Err(cause) => return Err(cause.into()),
        }
    }
    Ok(child.wait_with_output()?)
}
