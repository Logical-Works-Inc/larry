//! `/init` through the shipped binary (larry#684): the proposed `AGENTS.md` is a diff
//! in the pane, `n` writes nothing, `y` writes exactly it, no model is called, and a link in the
//! folder is refused. Source: AGENTS.md (agents.md), git-apply(1), CWE-59 (link following).

use super::*;

/// The scaffold of a folder holding one locked Rust crate.
const RUST_SCAFFOLD: &str = "# AGENTS.md\n\n## Languages\n\n- Rust\n\n## Build\n\n\
                             - `cargo build --locked`\n\n## Test\n\n- `cargo test --locked`\n";

/// The idle footer, painted only once the task has ended. A review's answer and its receipt are
/// painted before that, and a `/init` or Ctrl+C sent in between answers a task still running.
const SETTLED: &str = "enter send";

/// A fixture folder that is also a locked Rust crate, committed.
fn crate_folder() -> Journey<(origin::TempDir, origin::TempDir)> {
    let (state, work) = fixture()?;
    std::fs::write(work.path().join("Cargo.toml"), "[package]\nname = \"a\"\n")?;
    std::fs::write(work.path().join("Cargo.lock"), "version = 4\n")?;
    std::fs::create_dir_all(work.path().join("src"))?;
    std::fs::write(work.path().join("src/lib.rs"), "pub fn f() {}\n")?;
    origin::commit_all(work.path(), "crate")?;
    Ok((state, work))
}

/// The person types `/init`, reads the diff and says no: the folder is byte-identical. They type
/// it again and say yes: the folder holds exactly the scaffold and nothing else changed. A third
/// `/init` has nothing to add. The model is never called.
#[test]
fn tui_journey_init_writes_agents_md_only_after_yes() -> Journey {
    let (state, work) = crate_folder()?;
    let before = tree_hash(work.path())?;
    let ran = frame_in(
        &state,
        work,
        scripted(684, &[]),
        Box::new(|pty, mock, folder| {
            let written = folder.join("AGENTS.md");
            pty.wait_for(READY)?;
            pty.send("/init\r")?;
            pty.wait_for(REVIEW)?;
            pty.wait_for("AGENTS.md  new  +13 -0")?;
            pty.wait_for("+- `cargo test --locked`")?;
            assert!(!written.exists(), "written before the answer");
            pty.send("n")?;
            pty.wait_for("discarded")?;
            pty.wait_for(SETTLED)?;
            assert_eq!(tree_hash(folder)?, before, "a no changed the folder");

            pty.send("/init\r")?;
            pty.wait_for(REVIEW)?;
            assert!(!written.exists(), "written before the answer");
            pty.send("y")?;
            pty.wait_for(APPLIED)?;
            pty.wait_for("commands  0 run, 0 declined")?;
            pty.wait_for(SETTLED)?;
            assert_eq!(std::fs::read_to_string(&written)?, RUST_SCAFFOLD);

            pty.send("/init\r")?;
            pty.wait_for("Nothing to add: AGENTS.md")?;
            assert_eq!(std::fs::read_to_string(&written)?, RUST_SCAFFOLD);
            assert_eq!(mock.served(), 0, "/init called the model");
            Ok(())
        }),
    )?;
    assert_exited(&ran.status, "exits 0 after /init");
    let status = git_command(ran.work.path())
        .args(["status", "--porcelain"])
        .output()?;
    assert_eq!(String::from_utf8(status.stdout)?, "?? AGENTS.md\n");
    Ok(())
}

/// A `LARRY_TENANT` that spells the nil UUID names nobody (larry#480), so `/init` is refused by
/// name and the folder does not change. A named tenant gets the same folder's proposal.
#[test]
fn tui_journey_init_runs_for_a_named_tenant_and_for_no_nil_one() -> Journey {
    let (state, work) = crate_folder()?;
    let before = tree_hash(work.path())?;
    for (tenant, answered) in [
        ("00000000-0000-0000-0000-000000000000", false),
        ("acme", true),
    ] {
        super::mock_model::run(scripted(687, &[]), |mock| -> Journey {
            std::thread::scope(|owner| {
                let mut env = operator(state.path(), mock);
                env.push(("LARRY_TENANT", tenant.into()));
                let mut pty = Pty::open(owner, work.path(), &env)?;
                pty.wait_for(READY)?;
                pty.send("/init\r")?;
                if answered {
                    pty.wait_for(REVIEW)?;
                    pty.send("n")?;
                    pty.wait_for("discarded")?;
                    pty.wait_for(SETTLED)?;
                } else {
                    // The welcome box says it once; the answer to `/init` says it again.
                    pty.wait_until("refused /init", |screen| {
                        screen.matches("LARRY_TENANT is refused").count() >= 2
                    })?;
                }
                assert_eq!(mock.served(), 0, "/init called the model");
                pty.send(QUIT)?;
                let (status, _) = pty.finish()?;
                assert_exited(&status, "exits 0 after /init");
                Ok(())
            })
        })?;
        assert_eq!(tree_hash(work.path())?, before, "{tenant} changed it");
    }
    Ok(())
}

/// How many times the probe types `/init`.
const ROUNDS: usize = 20;

/// The time from `/init` to the review on a repository of 1,000 files, p50/p95/p99, and the
/// binary's sampled peak RSS: measured, never a pass condition.
#[test]
fn tui_journey_init_reports_p50_p95_p99_and_rss() -> Journey {
    let (state, work) = crate_folder()?;
    for module in 0..10 {
        let folder = work.path().join(format!("src/m{module}"));
        std::fs::create_dir_all(&folder)?;
        for file in 0..100 {
            std::fs::write(folder.join(format!("f{file}.rs")), "pub fn f() {}\n")?;
        }
    }
    origin::commit_all(work.path(), "a thousand files")?;
    let ran = frame_in(
        &state,
        work,
        scripted(686, &[]),
        Box::new(|pty, _, _| {
            pty.wait_for(READY)?;
            let pid = pty.pid()?;
            let mut taken = Vec::new();
            let mut peak = 0_u64;
            for _ in 0..ROUNDS {
                let sent = Instant::now();
                pty.send("/init\r")?;
                pty.wait_for(REVIEW)?;
                taken.push(sent.elapsed());
                peak = peak.max(sample(&pid)?.1);
                pty.send("n")?;
                pty.wait_for(SETTLED)?;
            }
            taken.sort();
            let figures = format!(
                "{{\"scope\":\"debug binary, 1002 files, /init to review\",\"samples\":{ROUNDS},\
                 \"p50_ms\":{:.1},\"p95_ms\":{:.1},\"p99_ms\":{:.1},\"sampled_max_rss_kib\":{peak}}}\n",
                nearest_rank(&taken, 50)?,
                nearest_rank(&taken, 95)?,
                nearest_rank(&taken, 99)?,
            );
            std::io::stderr().lock().write_all(figures.as_bytes())?;
            Ok(())
        }),
    )?;
    assert_exited(&ran.status, "exits 0 after the rounds");
    Ok(())
}

/// An `AGENTS.md` the person wrote keeps every line it has and gains only the sections it lacks.
/// A link at `AGENTS.md` or at a manifest is refused by name and the folder does not change.
#[test]
fn tui_journey_init_keeps_an_existing_file_and_refuses_a_link() -> Journey {
    let (state, work) = crate_folder()?;
    let mine = "# Mine\n\n## Build\n\nAsk me first.\n";
    std::fs::write(work.path().join("AGENTS.md"), mine)?;
    let ran = frame_in(
        &state,
        work,
        scripted(685, &[]),
        Box::new(|pty, _, folder| {
            let file = folder.join("AGENTS.md");
            pty.wait_for(READY)?;
            pty.send("/init\r")?;
            pty.wait_for(REVIEW)?;
            pty.wait_for("AGENTS.md  changed  +8 -0")?;
            assert_eq!(std::fs::read_to_string(&file)?, mine);
            pty.send("y")?;
            pty.wait_for(APPLIED)?;
            pty.wait_for(SETTLED)?;
            let added = "\n## Languages\n\n- Rust\n\n## Test\n\n- `cargo test --locked`\n";
            assert_eq!(std::fs::read_to_string(&file)?, format!("{mine}{added}"));

            for name in ["package.json", "AGENTS.md"] {
                let link = folder.join(name);
                if link.exists() {
                    std::fs::remove_file(&link)?;
                }
                std::os::unix::fs::symlink("README", &link)?;
                let before = tree_hash(folder)?;
                pty.send("/init\r")?;
                pty.wait_for(&format!("{name} is a symbolic link"))?;
                assert_eq!(tree_hash(folder)?, before, "a refusal changed the folder");
                // The copy's removal tells of the link too (larry#515); the refusal is last.
                let screen = pty.screen_text();
                assert!(!screen.contains("\"workspace\""), "{screen}");
                std::fs::remove_file(&link)?;
            }
            Ok(())
        }),
    )?;
    assert_exited(&ran.status, "exits 0 after a refusal");
    Ok(())
}
