//! Seeded fault simulations of `larry eval`'s infrastructure paths (larry#87, larry#399,
//! larry#576). Sources: POSIX `open` and `unlink` errors (EISDIR, ENOTDIR), a PATH that
//! lost its tools, and a non-UTF-8 state directory. Requirement: a fault that is not the
//! arm's doing is a typed error naming the task or the step, never a score, and an origin
//! the run could not finish is removed or left for the next sweep.

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use crate::eval::score::card;
use crate::eval::{
    EvalError, EvalPath, EvalTask, KeptOrigins, Origin, Prices, report_origin_kept, run, run_in,
    session_acceptance_passed, session_outcome,
};
use crate::executor::{ExecError, Settings, TaskError, origin_lock_path};
use crate::faults::tests::collected;
use crate::faults::{Fault, Faults};
use crate::sim_error::SimError;

/// What every test returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Rounds each seeded sweep runs; each round spawns real processes.
const ROUNDS: u64 = 4;

/// Settings over `state` whose PATH is `path` and which holds the `extra` variables.
/// The start names the key file beside its own tree (larry#913).
fn settings(state: &Path, path: &str, extra: &[(&str, &str)]) -> Result<Settings, ExecError> {
    let state = state.to_string_lossy().into_owned();
    let path = path.to_owned();
    let key = crate::executor::sim_tree::key_file(Path::new(&state))
        .map_err(ExecError::StateDir)?
        .display()
        .to_string();
    let extra: Vec<(String, String)> = extra
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    Settings::from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "PATH" => Some(path.clone()),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        other => extra
            .iter()
            .find(|pair| pair.0 == other)
            .map(|pair| pair.1.clone()),
    })
}

/// A command task named `id` over one origin file.
fn task(id: &str) -> EvalTask {
    EvalTask {
        id: id.to_owned(),
        files: vec![(String::from("README.md"), String::from("seed\n"))],
        goal: String::from("write o.txt"),
        path: EvalPath::Command,
        write: vec![String::from("o.txt")],
        acceptance: vec![String::from("test -s README.md")],
    }
}

/// An origin handle over `dir`, which nothing seeded.
fn unowned(state: &Path, dir: PathBuf) -> Result<Origin, io::Error> {
    let lock = state.join("unowned.lock");
    Ok(Origin {
        dir,
        _held: fs::File::create(&lock)?,
        lock,
    })
}

/// Kept origins told to an operator's channel nothing is expected on.
fn unheard() -> KeptOrigins<io::Sink> {
    KeptOrigins::new(Faults::operator(None), io::sink())
}

/// `Origin::create` reporting to a channel nothing is expected on.
fn create(settings: &Settings, index: usize, task: &EvalTask) -> Result<Origin, EvalError> {
    Origin::create(settings, index, task, &mut unheard())
}

/// The id and cause of an executor failure, or the error it was instead.
fn exec_failure<T>(result: Result<T, EvalError>) -> Result<(String, ExecError), SimError> {
    match result {
        Err(EvalError::Exec { id, cause }) => Ok((id, cause)),
        Err(_) => Err(SimError::Missing("an executor failure, not another error")),
        Ok(_) => Err(SimError::Missing("the fault, which went unreported")),
    }
}

/// The name `Origin::create` gives origin `index` of this process.
fn origin_name(index: usize) -> String {
    format!("origin-{}-{index}", std::process::id())
}

/// broken-machine: for seeded task ids and indexes, a lock path that is a directory, an
/// origin path that is a file and a PATH with no `git` are each the typed failure of that
/// step naming that task, and a stale origin a dead run left is replaced whole. Catches a
/// fault scored as the arm's, an origin built over another run's files, and a partial
/// origin left behind after the seed commit failed.
#[test]
fn sim_eval_every_origin_fault_is_typed_and_names_its_task() -> TestResult {
    let host = std::env::var("PATH")?;
    for seed in 0..ROUNDS {
        let mut rng = Seeded::from_seed(seed);
        let index = rng.index(64)?;
        let id = format!("task-{:08x}", rng.below(1 << 32)?);
        let state = crate::executor::sim_tree::scratch("larry-eval-faults")?;
        let eval = state.join("eval");
        let name = origin_name(index);
        let dir = eval.join(&name);
        let lock = origin_lock_path(&eval, &name);
        let wanted = task(&id);
        let healthy = settings(&state, &host, &[])?;

        fs::create_dir_all(&lock)?;
        let (named, cause) = exec_failure(create(&healthy, index, &wanted))?;
        assert_eq!(named, id, "seed {seed}: the lock fault names its task");
        assert!(
            matches!(cause, ExecError::Workspace(ref why) if why.kind() == io::ErrorKind::IsADirectory),
            "seed {seed}: {cause}"
        );
        fs::remove_dir(&lock)?;

        fs::write(&dir, b"a file where the origin goes")?;
        match create(&healthy, index, &wanted) {
            Err(EvalError::Origin { id: named, cause }) => {
                assert_eq!(named, id, "seed {seed}: the origin fault names its task");
                assert_eq!(cause.kind(), io::ErrorKind::NotADirectory, "seed {seed}");
            }
            Err(other) => return Err(format!("seed {seed}: {other}").into()),
            Ok(_) => return Err(format!("seed {seed}: an origin was built over a file").into()),
        }
        fs::remove_file(&dir)?;

        let bare = state.join("no-tools");
        fs::create_dir_all(&bare)?;
        let blind = settings(&state, &bare.to_string_lossy(), &[])?;
        let (named, cause) = exec_failure(create(&blind, index, &wanted))?;
        assert_eq!(named, id, "seed {seed}: the seed fault names its task");
        assert!(cause.to_string().contains("git"), "seed {seed}: {cause}");
        assert!(!dir.exists(), "seed {seed}: the partial origin is removed");
        assert!(!lock.exists(), "seed {seed}: its lock is removed");

        fs::create_dir_all(&dir)?;
        fs::write(dir.join("stale.txt"), b"a dead run's file")?;
        let origin = create(&healthy, index, &wanted)?;
        assert!(!dir.join("stale.txt").exists(), "seed {seed}: stale gone");
        assert_eq!(fs::read(dir.join("README.md"))?, b"seed\n", "seed {seed}");
        origin.remove()?;
        assert!(!dir.exists() && !lock.exists(), "seed {seed}: all removed");
    }
    Ok(())
}

/// broken-machine (larry#343): an origin discarded while its tree cannot be removed keeps
/// the entry for the next sweep and still removes the lock, so the sweep sees it unheld.
/// Catches a removal that skips the lock once the tree failed.
#[test]
fn sim_eval_a_discarded_origin_it_cannot_remove_keeps_the_tree_and_frees_the_lock() -> TestResult {
    let state = crate::executor::sim_tree::scratch("larry-eval-discard")?;
    let dir = state.join("not-a-directory");
    fs::write(&dir, b"x")?;
    let origin = unowned(&state, dir.clone())?;
    let lock = origin.lock.clone();
    unheard().discard(origin);
    assert!(dir.exists(), "the entry is left for the next sweep");
    assert!(!lock.exists(), "the lock is released and removed");
    Ok(())
}

/// An operator channel that takes `room` bytes and then refuses with `kind`, as a pipe
/// whose reader left or a full disk does.
struct Refusing {
    /// What it took.
    taken: Vec<u8>,
    /// How many more bytes it takes.
    room: usize,
    /// How it refuses.
    kind: io::ErrorKind,
}

impl io::Write for Refusing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let took = bytes.len().min(self.room);
        if took == 0 {
            return Err(io::Error::new(self.kind, "the channel refused"));
        }
        self.room = self.room.saturating_sub(took);
        self.taken.extend(bytes.iter().take(took));
        Ok(took)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A seeded name of `length` characters, quotes, newlines and a backslash among them.
fn hostile_name(rng: &mut Seeded, length: usize) -> Result<String, SimError> {
    const KEYS: [char; 8] = ['a', '7', ' ', '"', '\\', '\n', '\u{e9}', '{'];
    let mut name = String::new();
    for _ in 0..length {
        let at = rng.index(KEYS.len())?;
        name.push(
            *KEYS
                .get(at)
                .ok_or(SimError::Missing("a key to type the name with"))?,
        );
    }
    Ok(name)
}

/// broken-machine (larry#527, `EPIPE` and `ENOSPC`): for every seed the origin-kept event is
/// exactly one line of JSON naming the origin, the cause and the state directory, whatever
/// bytes they hold; a channel that refuses it at any byte hands that refusal back and the
/// next line counts the loss; a host that claims the channel takes it with nothing written;
/// and the arm then answers [`EvalError::Unreported`] with a card naming every such origin.
/// Catches a dropped write result, a line torn by a newline in a name, a second writer beside
/// the one channel and an origin missing from the card.
#[test]
fn sim_report_origin_kept_returns_write_error() -> TestResult {
    for seed in 0..64 {
        let mut rng = Seeded::from_seed(seed);
        let entry = PathBuf::from(format!("/state/eval/{}", hostile_name(&mut rng, 12)?));
        let refused = io::Error::other(hostile_name(&mut rng, 9)?);
        let faults = Faults::operator(Some(Path::new("/state")));

        let mut read = Vec::new();
        report_origin_kept(&faults, &mut read, &entry, &refused)?;
        let line = String::from_utf8(read)?;
        assert_eq!(line.matches('\n').count(), 1, "seed {seed}: {line:?}");
        assert!(line.ends_with('\n'), "seed {seed}: {line:?}");
        let event: Value = lgwks_std::json::from_str(line.trim_end())?;
        let wanted = json!({
            "sweep": "origin-kept",
            "entry": entry.display().to_string(),
            "refused": refused.to_string(),
            "state": "/state",
        });
        assert_eq!(event, wanted, "seed {seed}");

        let kind = if rng.index(2)? == 0 {
            io::ErrorKind::BrokenPipe
        } else {
            io::ErrorKind::StorageFull
        };
        let mut channel = Refusing {
            taken: Vec::new(),
            room: rng.index(line.len())?,
            kind,
        };
        let outcome = report_origin_kept(&faults, &mut channel, &entry, &refused);
        assert!(
            matches!(outcome, Err(ref cause) if cause.kind() == kind),
            "seed {seed}: {outcome:?}"
        );
        assert!(
            line.as_bytes().starts_with(&channel.taken),
            "seed {seed}: only a head of the line was taken"
        );

        let mut next = Vec::new();
        report_origin_kept(&faults, &mut next, &entry, &refused)?;
        let next: Value = lgwks_std::json::from_slice(&next)?;
        assert_eq!(
            next.get("lost").and_then(Value::as_u64),
            Some(1),
            "seed {seed}: the loss is counted"
        );

        let (hosted, seen) = collected(Some(Path::new("/state")));
        let mut unused = Vec::new();
        report_origin_kept(&hosted, &mut unused, &entry, &refused)?;
        assert!(unused.is_empty(), "seed {seed}: the host took the event");
        assert_eq!(
            seen.faults()?,
            vec![Fault::OriginKept {
                entry,
                refused: refused.to_string(),
            }],
            "seed {seed}"
        );
    }
    check_unreported_arms()
}

/// An arm that left `seed` origins behind over a channel that refuses every line answers
/// with all of them on its card; one that left none answers with the card alone.
fn check_unreported_arms() -> TestResult {
    let state = crate::executor::sim_tree::scratch("larry-eval-unreported")?;
    for count in 0..4_usize {
        let refusing = Refusing {
            taken: Vec::new(),
            room: 0,
            kind: io::ErrorKind::BrokenPipe,
        };
        let mut kept = KeptOrigins::new(Faults::operator(Some(&state)), refusing);
        let mut entries = Vec::new();
        for index in 0..count {
            let dir = state.join(format!("file-{count}-{index}"));
            fs::write(&dir, b"a file where an origin was")?;
            kept.discard(unowned(&state, dir.clone())?);
            entries.push(json!(dir.display().to_string()));
        }
        let scored = card("set", "model", Prices::micro(1, 1), &[]);
        match kept.finish(scored) {
            Ok(whole) => {
                assert_eq!(count, 0, "{count} origins left and no fault");
                assert!(whole.json().get("unreported_origins").is_none());
            }
            Err(fault @ EvalError::Unreported { .. }) => {
                let said = fault.to_string();
                assert!(said.contains("file-"), "the first origin is named: {said}");
                assert!(said.contains("the channel refused"), "{said}");
                let whole = fault.card().ok_or("the fault keeps its card")?;
                let listed: Vec<Value> = whole.json()["unreported_origins"]
                    .as_array()
                    .ok_or("the card lists the origins")?
                    .iter()
                    .map(|origin| origin["entry"].clone())
                    .collect();
                assert_eq!(listed, entries, "every origin, in the order left");
            }
            Err(other) => return Err(other.into()),
        }
    }
    Ok(())
}

/// Puts a directory where `state` keeps its database, replacing any database there.
fn break_store(state: &Path) -> io::Result<()> {
    let database = state.join("executor.db");
    if database.try_exists()? {
        fs::remove_file(&database)?;
    }
    fs::create_dir_all(&database)
}

/// Whether `cause` is the key store refusing a directory where its database goes.
fn key_store_is_a_directory(cause: &ExecError) -> bool {
    matches!(cause, ExecError::KeyStore(why) if why.kind() == io::ErrorKind::IsADirectory)
}

/// broken-machine (larry#598): on a PATH with no `sh` the verifier never runs, so the scorer
/// returns the typed spawn refusal naming the task, on Linux under `setsid` as on macOS; a
/// verifier that ran and whose own inner tool is missing still rejects.
#[test]
fn sim_eval_a_verifier_missing_from_path_is_never_a_rejection() -> TestResult {
    let host = std::env::var("PATH")?;
    let state = crate::executor::sim_tree::scratch("larry-eval-missing-verifier")?;
    let empty = state.join("no-tools");
    let work = state.join("work");
    fs::create_dir_all(&empty)?;
    fs::create_dir_all(&work)?;
    let origin = unowned(&state, work)?;
    let mut wanted = task("no-verifier");

    let lacking = settings(&state, &empty.to_string_lossy(), &[])?;
    let (named, cause) = exec_failure(session_acceptance_passed(&origin, &lacking, &wanted))?;
    assert_eq!(named, "no-verifier", "the refusal names its task");
    assert!(
        matches!(
            cause,
            ExecError::Spawn { ref argv0, ref source }
                if argv0 == "sh" && source.kind() == io::ErrorKind::NotFound
        ),
        "and the program the host lacks: {cause}"
    );

    wanted.acceptance = vec![String::from("larry-no-such-inner-tool")];
    let configured = settings(&state, &host, &[])?;
    assert!(
        !session_acceptance_passed(&origin, &configured, &wanted)?,
        "a verifier that ran and failed is a rejection"
    );
    Ok(())
}

/// An `sh` the kernel would not execute: its task's name, bytes and mode, and the refusal, an
/// error kind or a raw errno.
type Unrunnable<'bytes> = (&'static str, &'bytes [u8], u32, Result<io::ErrorKind, i32>);

/// broken-machine (larry#631): an `sh` on the PATH that the kernel would not execute (its
/// interpreter missing, no execute bit, random bytes, another CPU's) is never a rejection, while
/// a verifier that itself exits 126 or 127 is one.
#[test]
fn sim_eval_an_unrunnable_verifier_is_never_a_rejection() -> TestResult {
    let host = std::env::var("PATH")?;
    let state = crate::executor::sim_tree::scratch("larry-eval-unrunnable")?;
    let work = state.join("work");
    fs::create_dir_all(&work)?;
    let origin = unowned(&state, work)?;
    let noexec = rustix::io::Errno::NOEXEC.raw_os_error();
    // A `PowerPC` Mach-O head: EBADARCH (86) to XNU, no format Linux knows.
    let other_cpu: &[u8] = b"\xcf\xfa\xed\xfe\x12\x00\x00\x01\x00\x00\x00\x00\x02\x00\x00\x00";
    let broken: [Unrunnable<'_>; 4] = [
        (
            "interpreter",
            b"#!/larry-no-such-interpreter\n",
            0o755,
            Ok(io::ErrorKind::NotFound),
        ),
        (
            "mode",
            b"#!/bin/sh\n",
            0o644,
            Ok(io::ErrorKind::PermissionDenied),
        ),
        ("bytes", b"\x00\x01\x02\x03", 0o755, Err(noexec)),
        (
            "arch",
            other_cpu,
            0o755,
            Err(if cfg!(target_os = "macos") {
                86
            } else {
                noexec
            }),
        ),
    ];
    for (name, body, mode, wanted_error) in broken {
        let tools = state.join(name);
        fs::create_dir_all(&tools)?;
        fs::write(tools.join("sh"), body)?;
        fs::set_permissions(tools.join("sh"), fs::Permissions::from_mode(mode))?;
        let lacking = settings(&state, &tools.to_string_lossy(), &[])?;
        let wanted = task(name);
        let (named, cause) = exec_failure(session_acceptance_passed(&origin, &lacking, &wanted))?;
        assert_eq!(named, name, "the refusal names its task");
        let ExecError::Spawn {
            ref argv0,
            ref source,
        } = cause
        else {
            return Err(format!("{name}: not a spawn refusal: {cause}").into());
        };
        assert_eq!(argv0, "sh", "{name}: the program is named");
        match wanted_error {
            Ok(kind) => assert_eq!(source.kind(), kind, "{name}: {source}"),
            Err(raw) => assert_eq!(source.raw_os_error(), Some(raw), "{name}: {source}"),
        }
    }

    let configured = settings(&state, &host, &[])?;
    for code in ["exit 126", "exit 127"] {
        let mut wanted = task("own-exit");
        wanted.acceptance = vec![String::from(code)];
        assert!(
            !session_acceptance_passed(&origin, &configured, &wanted)?,
            "{code}: a verifier's own exit is its judgement"
        );
    }
    Ok(())
}

/// broken-machine (larry#217): a session verifier whose origin is gone, so `sh` cannot start
/// in it, or whose ledger cannot open, is an infrastructure failure naming the task, never a
/// rejected session.
#[test]
fn sim_eval_a_verifier_the_host_cannot_run_is_never_a_rejection() -> TestResult {
    let host = std::env::var("PATH")?;
    let state = crate::executor::sim_tree::scratch("larry-eval-verifier")?;
    let wanted = task("verify");
    let configured = settings(&state, &host, &[])?;

    let gone = unowned(&state, state.join("never-made"))?;
    let (named, cause) = exec_failure(session_acceptance_passed(&gone, &configured, &wanted))?;
    assert_eq!(named, "verify");
    assert!(matches!(cause, ExecError::Spawn { .. }), "{cause}");

    let work = state.join("work");
    fs::create_dir_all(&work)?;
    let origin = unowned(&state, work)?;
    let broken = state.join("broken");
    let unopenable = settings(&broken, &host, &[])?;
    break_store(&broken)?;
    let (named, cause) = exec_failure(session_acceptance_passed(&origin, &unopenable, &wanted))?;
    assert_eq!(named, "verify");
    assert!(key_store_is_a_directory(&cause), "{cause}");
    Ok(())
}

/// fat-finger and hostile-path: a session whose origin is gone, a command task with no
/// acceptance command and a state directory that is not UTF-8 (CWE-176) each stop with
/// their typed error before any model call. Catches an unrunnable task scored as a
/// refusal or a rejection.
#[test]
fn sim_eval_a_task_that_cannot_start_stops_the_arm_typed() -> TestResult {
    let host = std::env::var("PATH")?;
    let state = crate::executor::sim_tree::scratch("larry-eval-unstartable")?;
    let configured = settings(&state, &host, &[])?;

    let missing = unowned(&state, state.join("never-made"))?;
    let mut session = task("gone");
    session.path = EvalPath::Session;
    let (named, cause) = exec_failure(session_outcome(&missing, &configured, &session))?;
    assert_eq!(named, "gone");
    assert!(matches!(cause, ExecError::Session(_)), "{cause}");

    let work = unowned(&state, state.join("work"))?;
    let mut unchecked = task("unchecked");
    unchecked.acceptance = Vec::new();
    let (named, cause) = exec_failure(run_in(&work, &configured, &unchecked))?;
    assert_eq!(named, "unchecked");
    assert!(
        matches!(cause, ExecError::Task(TaskError::CommandCount { count: 0 })),
        "{cause}"
    );

    let raw = PathBuf::from(OsString::from_vec(b"/nowhere/\xff".to_vec()));
    let unspeakable = unowned(&state, raw.clone())?;
    match run_in(&unspeakable, &configured, &task("bytes")) {
        Err(EvalError::StatePath(path)) => assert_eq!(path, raw),
        Err(other) => return Err(format!("not a state path refusal: {other}").into()),
        Ok(outcome) => return Err(format!("a non-UTF-8 origin ran: {outcome:?}").into()),
    }
    Ok(())
}

/// broken-machine: an arm whose route ledger cannot open stops as `(route)`, and one whose
/// origin area is a file stops as `(sweep)`; neither scores a card. Catches a broken state
/// directory reported as an unconfigured model.
#[test]
fn sim_eval_a_broken_state_directory_stops_before_the_first_task() -> TestResult {
    let host = std::env::var("PATH")?;
    let state = crate::executor::sim_tree::scratch("larry-eval-state")?;
    let set = br#"{"name":"s","tasks":[{"id":"one","files":{"README.md":"x"},"goal":"g","write":["o.txt"],"acceptance":["true"]}]}"#;
    let route = [
        ("LARRY_MODEL_URL", "http://127.0.0.1:1/v1"),
        ("LARRY_MODEL", "sim-model"),
        ("LARRY_MODEL_KEY", "k"),
    ];
    let prices = || Ok(Prices::micro(1, 1));

    let broken = state.join("route");
    let configured = settings(&broken, &host, &route)?;
    break_store(&broken)?;
    let (named, cause) = exec_failure(run(set, &configured, prices()))?;
    assert_eq!(named, "(route)");
    assert!(key_store_is_a_directory(&cause), "{cause}");

    let swept = state.join("sweep");
    fs::create_dir_all(&swept)?;
    fs::write(swept.join("eval"), b"a file where origins go")?;
    let (named, cause) = exec_failure(run(set, &settings(&swept, &host, &route)?, prices()))?;
    assert_eq!(named, "(sweep)");
    assert!(
        cause.to_string().to_lowercase().contains("not a directory"),
        "{cause}"
    );
    Ok(())
}

/// larry#782: a state directory and an `eval` area an earlier release left open to other users
/// are narrowed to their owner before an origin is made in them (CWE-732).
#[test]
fn sim_eval_an_origin_area_left_open_is_narrowed() -> TestResult {
    let host = std::env::var("PATH")?;
    let held = crate::executor::sim_tree::scratch("larry-eval-open-area")?;
    let state = held.join("state");
    let eval = state.join("eval");
    fs::create_dir_all(&eval)?;
    for directory in [&state, &eval] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o777))?;
    }
    let configured = settings(&state, &host, &[])?;
    create(&configured, 0, &task("narrowed"))?;
    for directory in [&state, &eval] {
        let mode = fs::metadata(directory)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{} is open to others", directory.display());
    }
    Ok(())
}
