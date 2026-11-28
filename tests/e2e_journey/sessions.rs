//! The terminal's session row across a kill -9 (larry#256, larry#578): every
//! turn is held in the state database, so a killed terminal leaves its
//! transcript behind. Source: POSIX `kill(2)`; `SQLite` atomic commit.

use lgwks_deps::storefront::rusqlite::Connection;

use super::journey::{background_kill_frame, background_pid};
use super::pty::Launch;
use super::*;

/// One stored row: its name, model and snapshot JSON.
type Row = (String, String, String);

/// The rows `tui_sessions` holds in the state database under `state`.
fn rows(state: &Path) -> Journey<Vec<Row>> {
    let store = Connection::open(state.join("executor.db"))?;
    let mut statement = store.prepare("SELECT name, model, transcript FROM tui_sessions")?;
    let mapped = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(mapped.collect::<Result<_, _>>()?)
}

/// Kills the terminal's `larry` with `kill -9`, which runs no destructor, and reaps it.
fn kill_hard(pty: Pty<'_>) -> Journey {
    let pid = pty.pid()?;
    let killed = Command::new("kill").args(["-9", &pid]).status()?;
    assert!(killed.success(), "kill -9 {pid} was delivered");
    let (status, _) = pty.finish()?;
    assert!(!status.success(), "kill -9 left a success: {status}");
    Ok(())
}

/// Runs `body` with the operator's settings for a mock gateway that follows `config`.
fn against(
    state: &Path,
    config: Config,
    body: impl FnOnce(&[(&'static str, std::ffi::OsString)]) -> Journey,
) -> Journey {
    mock_model::run(config, |mock| body(&operator(state, mock)))
}

/// `/quit` during a command ends it and leaves once the session ends: the turn
/// that ends it is the one that quits, and it is still held in the row.
#[test]
fn tui_journey_a_quit_during_a_command_saves_its_last_turn() -> Journey {
    let (state, work, workspaces, config) = background_kill_frame()?;
    mock_model::run(config, |mock| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let mut pty = Pty::open(owner, work.path(), &operator(state.path(), mock))?;
            ask(&mut pty)?;
            pty.send("y")?;
            pty.wait_for("esc to interrupt")?;
            background_pid(&workspaces)?;
            pty.send("/quit\r")?;
            assert_exited(&pty.finish()?.0, "/quit exits 0");
            let kept = rows(state.path())?;
            let (_, _, transcript) = kept.first().cloned().ok_or("the row")?;
            assert!(
                transcript.contains("Interrupted. Nothing more runs."),
                "the row holds the turn that quit: {transcript}"
            );
            Ok(())
        })
    })
}

/// A turn is on disk before the terminal dies: kill -9 leaves one row holding
/// the transcript, and the next start adds its own row beside it.
#[test]
fn tui_journey_a_killed_terminal_keeps_its_session_row() -> Journey {
    let (state, work) = fixture()?;
    mock_model::run(scripted(3, &[]), |mock| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let env = operator(state.path(), mock);
            let mut pty = Pty::open(owner, work.path(), &env)?;
            pty.wait_for(READY)?;
            pty.send("/status\r")?;
            pty.wait_for("model: mock-model")?;
            // The frame is stored after each turn's input, so the first turn is
            // on disk by the time the second one paints.
            pty.send("/help\r")?;
            pty.wait_for("/quit leaves Larry")?;
            kill_hard(pty)?;
            let kept = rows(state.path())?;
            assert_eq!(kept.len(), 1, "one terminal, one row: {kept:?}");
            let (name, model, transcript) = kept.first().cloned().ok_or("the row")?;
            assert_eq!((name.as_str(), model.as_str()), ("Session 1", "mock-model"));
            assert!(
                transcript.contains("model: mock-model"),
                "the row holds the turn that ran before the kill: {transcript}"
            );
            let mut fresh = Pty::open(owner, work.path(), &env)?;
            fresh.wait_for(READY)?;
            fresh.send(QUIT)?;
            assert_exited(&fresh.finish()?.0, "Ctrl+C exits 0");
            assert_eq!(rows(state.path())?.len(), 2, "each start holds its own row");
            Ok(())
        })
    })
}

/// A first terminal makes the one row and quits; the row is then enlarged to `answers` of
/// `body` ([`enlarge`]) and its transcript returned.
fn big_row<'scope, 'env>(
    owner: &'scope std::thread::Scope<'scope, 'env>,
    work: &Path,
    env: &[(&'static str, std::ffi::OsString)],
    state: &Path,
    answers: u32,
    body: &str,
) -> Journey<String> {
    let mut first = Pty::open(owner, work, env)?;
    first.wait_for(READY)?;
    first.send(QUIT)?;
    assert_exited(&first.finish()?.0, "Ctrl+C exits 0");
    enlarge(state, answers, body)
}

/// Keys timed one at a time while a long session is on screen.
const TYPED: u32 = 20;
/// Answers of the long session typed into: with 60,000 bytes each the row is 3.8 MB, near its
/// 4 MiB bound.
const LONG_ANSWERS: u32 = 64;

/// The stamp of the row named `big`: every write of the row moves it.
fn big_stamp(state: &Path) -> Journey<i64> {
    let store = Connection::open(state.join("executor.db"))?;
    Ok(store.query_row(
        "SELECT updated FROM tui_sessions WHERE name = 'big'",
        [],
        |row| row.get(0),
    )?)
}

/// Typing into a long session writes nothing to its row (larry#656): the composer is not part
/// of what the row stores, so the stamp is the one the resume left. Each key's echo, which
/// waits for the turn before it, is timed, and the writes seen between keys are counted; both
/// are printed. Source: `SQLite` atomic commit rewrites every changed page.
#[test]
fn tui_journey_typing_into_a_long_session_writes_nothing() -> Journey {
    let (state, work) = fixture()?;
    against(state.path(), scripted(656, &[]), |env| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let body = format!("{}\n", "x".repeat(59)).repeat(1_000);
            let big = big_row(owner, work.path(), env, state.path(), LONG_ANSWERS, &body)?;
            let mut pty = resumed_big(owner, work.path(), env, state.path(), &big, &Launch::Bare)?;
            // This echo proves the resume turn was saved: the next turn read the key.
            let mut typed = String::from("zq");
            pty.send(&typed)?;
            pty.wait_for(&typed)?;
            let resumed = big_stamp(state.path())?;
            let mut seen = resumed;
            let mut writes = 0_u32;
            let mut spent = Vec::new();
            for _ in 0..TYPED {
                typed.push('z');
                let from = Instant::now();
                pty.send("z")?;
                pty.wait_for(&typed)?;
                spent.push(from.elapsed());
                let stamp = big_stamp(state.path())?;
                writes = writes.saturating_add(u32::from(stamp != seen));
                seen = stamp;
            }
            pty.send(CLEAR)?;
            pty.send(QUIT)?;
            assert_exited(&pty.finish()?.0, "Ctrl+C exits 0");
            spent.sort_unstable();
            let figure = format!(
                "{{\"keys\":{TYPED},\"row_writes\":{writes},\"row_bytes\":{},\
                 \"key_echo_p50_ms\":{:.1},\"key_echo_p99_ms\":{:.1}}}\n",
                big.len(),
                nearest_rank(&spent, 50)?,
                nearest_rank(&spent, 99)?,
            );
            std::io::stderr().lock().write_all(figure.as_bytes())?;
            assert_eq!(big_stamp(state.path())?, resumed, "typing wrote the row");
            Ok(())
        })
    })
}

/// Adds `held` rows beside the one row under `state`, same tenant and folder, 2 KiB each.
fn fill(state: &Path, held: u32) -> Journey {
    let added = Connection::open(state.join("executor.db"))?.execute(
        "WITH RECURSIVE held(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM held WHERE n < ?1) \
         INSERT INTO tui_sessions (tenant, id, name, folder, model, updated, transcript) \
         SELECT tenant, printf('row-%05d', n), printf('held %05d', n), folder, model, n, \
         printf('%.2048c', 'x') FROM held, (SELECT tenant, folder, model FROM tui_sessions LIMIT 1)",
        [held],
    )?;
    assert_eq!(added, usize::try_from(held)?, "every row was added");
    Ok(())
}

/// `/resume` over a full tenant, ten thousand sessions of one folder, through the shipped
/// binary: keys to painted listing p50/p95/p99 and the RSS it held, printed and never a pass
/// condition.
#[test]
fn tui_journey_a_full_session_store_lists_and_reports_latency_and_rss() -> Journey {
    let (state, work) = fixture()?;
    against(state.path(), scripted(10, &[]), |env| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let mut first = Pty::open(owner, work.path(), env)?;
            first.wait_for(READY)?;
            first.send(QUIT)?;
            assert_exited(&first.finish()?.0, "Ctrl+C exits 0");
            // With the next terminal's own row the tenant is at its bound of 10,000.
            fill(state.path(), 9_998)?;
            let mut pty = Pty::open(owner, work.path(), env)?;
            pty.wait_for(READY)?;
            let pid = pty.pid()?;
            let mut latencies = Vec::with_capacity(ROUND_TRIPS);
            let mut peak = 0;
            for round in 0..ROUND_TRIPS {
                let sent = Instant::now();
                pty.send("/resume\r")?;
                // 9,999 other rows, the newest 20 listed.
                pty.wait_for("9979 older;")?;
                latencies.push(sent.elapsed());
                peak = peak.max(sample(&pid)?.1);
                // The echo of what is typed after /clear shows the listing is gone.
                pty.send("/clear\r")?;
                let token = format!("zq{round}x");
                pty.send(&token)?;
                pty.wait_for(&token)?;
                pty.send(CLEAR)?;
                pty.wait_for(READY)?;
            }
            pty.send(QUIT)?;
            assert_exited(&pty.finish()?.0, "Ctrl+C exits 0");
            print_figures("/resume over 10000 sessions", "list", &mut latencies, peak)
        })
    })
}

/// Runs the mock's first task to its applied change and its painted receipt.
fn apply_a_task(pty: &mut Pty<'_>) -> Journey {
    ask(pty)?;
    pty.send("y")?;
    pty.wait_for(REVIEW)?;
    pty.send("y")?;
    pty.wait_for(APPLIED)?;
    pty.wait_for("digest    ")
}

/// The first receipt digest the one row under `state` holds.
fn stored_digest(state: &Path) -> Journey<String> {
    let (_, _, transcript) = rows(state)?.into_iter().next().ok_or("the row")?;
    let held: lgwks_std::json::Value = lgwks_std::json::from_str(&transcript)?;
    held.get("receipts")
        .and_then(|receipts| receipts.get(0))
        .and_then(|receipt| receipt.get("digest"))
        .and_then(lgwks_std::json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("the row holds no receipt digest: {transcript}").into())
}

/// Keys to painted line of `/export`, each to a new file, and the RSS it held: printed, never a
/// pass condition.
fn export_figures(pty: &mut Pty<'_>) -> Journey {
    let pid = pty.pid()?;
    let mut latencies = Vec::with_capacity(ROUND_TRIPS);
    let mut peak = 0;
    for round in 0..ROUND_TRIPS {
        let sent = Instant::now();
        pty.send(&format!("/export round{round}.md\r"))?;
        pty.wait_for(&format!("exported to round{round}.md"))?;
        latencies.push(sent.elapsed());
        peak = peak.max(sample(&pid)?.1);
    }
    print_figures(
        "/export of a one task session",
        "export",
        &mut latencies,
        peak,
    )
}

/// One line of latency percentiles and the sampled peak RSS on standard error.
fn print_figures(scope: &str, name: &str, latencies: &mut [Duration], peak: u64) -> Journey {
    latencies.sort();
    let figures = format!(
        "{{\"scope\":\"shipped debug binary, {scope}\",\"samples\":{},\"{name}_p50_ms\":{:.1},\
         \"{name}_p95_ms\":{:.1},\"{name}_p99_ms\":{:.1},\"sampled_max_rss_kib\":{peak}}}\n",
        latencies.len(),
        nearest_rank(latencies, 50)?,
        nearest_rank(latencies, 95)?,
        nearest_rank(latencies, 99)?,
    );
    Ok(std::io::stderr().lock().write_all(figures.as_bytes())?)
}

/// `/recap` sums the session with no further model call, `/export` writes it inside the folder
/// as Markdown with every receipt digest, and it never overwrites a file, follows a link or
/// leaves the folder (larry#609). Source: `CommonMark` 0.31 section 4.5 (fenced code), CWE-22
/// (path traversal), CWE-59 (link following).
#[test]
fn tui_journey_export_writes_the_session_and_recap_sums_it() -> Journey {
    use std::os::unix::fs::PermissionsExt as _;
    let (state, work) = fixture()?;
    let (_, elsewhere) = fixture()?;
    let replies = [COMMAND, r#"{"done":"wrote hello.txt"}"#];
    against(state.path(), scripted(609, &replies), |env| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let mut pty = Pty::open(owner, work.path(), env)?;
            apply_a_task(&mut pty)?;
            pty.wait_for("wrote hello.txt")?;
            std::os::unix::fs::symlink(elsewhere.path(), work.path().join("out"))?;

            pty.send("/recap\r")?;
            pty.wait_for("recap: 1 task, 1 command")?;
            pty.wait_for("last answer: wrote hello.txt")?;
            pty.send("/export\r")?;
            pty.wait_for("exported to session-1.md")?;
            let written = work.path().join("session-1.md");
            let exported = std::fs::read_to_string(&written)?;
            let digest = stored_digest(state.path())?;
            for held in [&digest, "write hello.txt", "printf 'hello", "applied"] {
                assert!(exported.contains(held), "{held:?} is missing: {exported}");
            }
            let mode = std::fs::metadata(&written)?.permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "a transcript is the person's alone");

            pty.send("/export\r")?;
            pty.wait_for("session-1.md already exists")?;
            assert_eq!(std::fs::read_to_string(&written)?, exported);
            for (typed, said) in [
                ("../escape.md", "../escape.md is outside"),
                ("out/escape.md", "never follows a link"),
                (".git/escape.md", ".git/escape.md is inside"),
            ] {
                pty.send(&format!("/export {typed}\r"))?;
                pty.wait_for(said)?;
            }
            pty.send("/export notes.md\r")?;
            pty.wait_for("exported to notes.md")?;
            export_figures(&mut pty)?;
            pty.send(QUIT)?;
            assert_exited(&pty.finish()?.0, "Ctrl+C exits 0");

            assert!(work.path().join("notes.md").exists());
            let above = work.path().parent().ok_or("the folder has a parent")?;
            for refused in [
                above.join("escape.md"),
                elsewhere.path().join("escape.md"),
                work.path().join(".git/escape.md"),
            ] {
                assert!(!refused.exists(), "{} was written", refused.display());
            }
            Ok(())
        })
    })
}

/// Answers of the session a mid-export kill writes.
const BIG_ANSWERS: u32 = 16;
/// DEL characters in one answer. The row stores each in one byte and `/export` writes it as the
/// 12 byte marker `⟨U+007F⟩`, so 192 KB of session exports to about 2.3 MB.
const ANSWER_DELS: usize = 12_000;
/// The `ulimit -f` blocks the killed terminal may write to any one file. A shell counts a block
/// as 512 or 1024 bytes: either way the limit is above all its state database and log write
/// before the export, and below the export.
const EXPORT_BLOCKS: u64 = 1_600;

/// Names the one row under `state` `big`, gives it `count` answers of `body` and returns that
/// transcript.
fn enlarge(state: &Path, count: u32, body: &str) -> Journey<String> {
    use lgwks_std::json::{Value, from_str, json, to_string};
    let (_, _, transcript) = rows(state)?.into_iter().next().ok_or("the row")?;
    let mut held: Value = from_str(&transcript)?;
    let answers = (0..count)
        .map(|at| json!({ "Said": format!("answer {at:04} \n{body}") }))
        .collect();
    *held.get_mut("entries").ok_or("the row holds no entries")? = Value::Array(answers);
    let big = to_string(&held)?;
    let renamed = Connection::open(state.join("executor.db"))?.execute(
        "UPDATE tui_sessions SET name = 'big', transcript = ?1",
        [&big],
    )?;
    assert_eq!(renamed, 1, "the one row");
    Ok(big)
}

/// Every name in `folder`.
fn names(folder: &Path) -> Journey<std::collections::BTreeSet<std::ffi::OsString>> {
    Ok(std::fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<_, _>>()?)
}

/// `path` is the whole export of the large session, first answer to receipts.
fn assert_whole_export(path: &Path) -> Journey {
    let text = std::fs::read_to_string(path)?;
    let last = format!("answer {:04} ", BIG_ANSWERS.saturating_sub(1));
    assert!(
        text.starts_with("# Larry session\n")
            && text.contains("answer 0000 ")
            && text.contains(&last)
            && text.ends_with("## receipts\n\n```text\nnone\n```\n\n"),
        "a part file stands under the name: {} bytes",
        text.len()
    );
    Ok(())
}

/// A fresh terminal, started as `launch` says, that has resumed the session `big`, first put
/// back in its row so no line an earlier terminal printed is on screen.
fn resumed_big<'scope, 'env>(
    owner: &'scope std::thread::Scope<'scope, 'env>,
    work: &Path,
    env: &[(&'static str, std::ffi::OsString)],
    state: &Path,
    big: &str,
    launch: &Launch<'_>,
) -> Journey<Pty<'scope>> {
    let put = Connection::open(state.join("executor.db"))?.execute(
        "UPDATE tui_sessions SET transcript = ?1 WHERE name = 'big'",
        [big],
    )?;
    assert_eq!(put, 1, "the one large row");
    let mut pty = Pty::launch(owner, work, env, launch)?;
    pty.wait_for(READY)?;
    pty.send("/resume big\r")?;
    pty.wait_for("resumed big.")?;
    Ok(pty)
}

/// A kill while `/export` is writing (larry#609): the name never holds a part, and the next
/// `/export` of it succeeds and leaves no other file. The kernel kills the writer on the write
/// that crosses [`EXPORT_BLOCKS`], so the kill lands inside the export at any host load; a kill
/// timed from outside raced the publication and missed its wait under load (larry#639). Source:
/// POSIX `setrlimit(2)` `RLIMIT_FSIZE` and `SIGXFSZ`, `link(2)`, `fsync(2)`.
#[test]
fn tui_journey_a_kill_mid_export_leaves_no_part_file_and_the_next_export_succeeds() -> Journey {
    let (state, work) = fixture()?;
    against(state.path(), scripted(613, &[]), |env| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let dels = "\u{7f}".repeat(ANSWER_DELS);
            let big = big_row(owner, work.path(), env, state.path(), BIG_ANSWERS, &dels)?;
            let before = names(work.path())?;
            let target = work.path().join("big.md");

            let limited = Launch::FileLimit(EXPORT_BLOCKS);
            let mut pty = resumed_big(owner, work.path(), env, state.path(), &big, &limited)?;
            // Pasted, so the whole line arrives as one turn.
            pty.send("\x1b[200~/export big.md\x1b[201~")?;
            pty.wait_for("/export big.md")?;
            pty.send("\r")?;
            let (status, _) = pty.finish()?;
            assert!(!status.success(), "the limit left a success: {status}");
            assert!(!target.exists(), "a killed export took its name");
            let left: Vec<_> = names(work.path())?.difference(&before).cloned().collect();
            let [ref part] = *left.as_slice() else {
                return Err(format!("the killed export left {left:?}").into());
            };
            assert!(
                part.to_str().is_some_and(|name| {
                    name.starts_with(".larry-export-") && name.ends_with(".part")
                }),
                "not a part file: {part:?}"
            );
            let written = std::fs::read(work.path().join(part))?;
            // The larger block size: the bound that holds under either shell.
            let limit = EXPORT_BLOCKS.saturating_mul(1_024);
            assert!(
                u64::try_from(written.len())? <= limit,
                "{} bytes passed the limit of {limit}",
                written.len()
            );

            let mut next = resumed_big(owner, work.path(), env, state.path(), &big, &Launch::Bare)?;
            next.send("/export big.md\r")?;
            next.wait_for("exported to big.md")?;
            next.send(QUIT)?;
            assert_exited(&next.finish()?.0, "Ctrl+C exits 0");
            assert_whole_export(&target)?;
            let whole = std::fs::read(&target)?;
            assert!(
                u64::try_from(whole.len())? > limit,
                "the export fits under the limit, so no kill could land in it"
            );
            assert!(whole.starts_with(&written), "the part is no prefix");
            let mut after = before;
            after.insert(std::ffi::OsString::from("big.md"));
            assert_eq!(names(work.path())?, after, "no other file stays");
            let figure = format!(
                "{{\"killed_export_bytes\":{},\"whole_export_bytes\":{}}}\n",
                written.len(),
                whole.len()
            );
            Ok(std::io::stderr().lock().write_all(figure.as_bytes())?)
        })
    })
}

/// The issue's proof (larry#256, larry#603): a task runs, the terminal is killed with
/// kill -9, and a fresh `larry` lists the session under `/resume`, brings its transcript
/// and pane back, and forks it: the fork takes the later turns and the original row keeps
/// what it held. `/new` then starts an empty session beside both.
#[test]
fn tui_journey_a_killed_terminal_resumes_its_session_and_forks_it() -> Journey {
    let (state, work) = fixture()?;
    let replies = [COMMAND, r#"{"done":"wrote hello.txt"}"#];
    against(state.path(), scripted(603, &replies), |env| -> Journey {
        std::thread::scope(|owner| -> Journey {
            let mut pty = Pty::open(owner, work.path(), env)?;
            apply_a_task(&mut pty)?;
            kill_hard(pty)?;

            let mut fresh = Pty::open(owner, work.path(), env)?;
            fresh.wait_for(READY)?;
            // The listing leaves out this terminal's own empty row, so 1 is the killed one.
            fresh.send("/resume\r")?;
            fresh.wait_for("1. Session 1")?;
            fresh.send("/resume 1\r")?;
            fresh.wait_for("resumed Session 1.")?;
            fresh.wait_for("write hello.txt")?;
            fresh.wait_for("commands  1 run, 0 declined, 0 interrupted")?;
            fresh.wait_for("digest    ")?;
            fresh.send("/rename demo\r")?;
            fresh.wait_for("renamed to demo.")?;
            fresh.send("/fork\r")?;
            fresh.wait_for("forked demo as demo fork.")?;
            fresh.send("/help\r")?;
            fresh.wait_for("/quit leaves Larry")?;
            fresh.send("/new\r")?;
            fresh.wait_for("started Session 2.")?;
            fresh.send(QUIT)?;
            assert_exited(&fresh.finish()?.0, "Ctrl+C exits 0");

            let kept = rows(state.path())?;
            let held = |name: &str| {
                kept.iter()
                    .find(|row| row.0 == name)
                    .map(|row| row.2.as_str())
                    .ok_or_else(|| format!("no row {name}: {kept:?}"))
            };
            let (original, fork, started) = (held("demo")?, held("demo fork")?, held("Session 2")?);
            assert!(original.contains("write hello.txt") && fork.contains("write hello.txt"));
            assert!(
                fork.contains("/quit leaves Larry") && !original.contains("/quit leaves Larry"),
                "the fork diverged and the original did not: {original}"
            );
            assert!(
                !started.contains("write hello.txt"),
                "a new session starts empty: {started}"
            );
            Ok(())
        })
    })
}
