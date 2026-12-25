//! Simulations of the skills a session loads (larry#795). Source: Agent Skills
//! (agentskills.io, `.agents/skills/<name>/SKILL.md`), CWE-59 (link following),
//! CWE-400 (uncontrolled resource consumption) and CWE-150 (a name that writes to
//! the terminal). Requirement: one tenant's choice never reaches another, what
//! cannot be loaded says why and sends nothing, each bound holds exactly, the
//! person's skill beats the folder's, and the report names what was sent.

use std::collections::BTreeSet;
use std::path::Path;

use lgwks_std::json::json;
use lgwks_std::seeded::Seeded;

use super::{
    MAX_ENTRIES, MAX_OFF, MAX_SENT_BYTES, MAX_SKILL_BYTES, MAX_SKILLS, load, skills_command,
};
use crate::executor::sim_gateway::{Reply, Scripted, StubGateway, TestResult};
use crate::executor::sim_tree::scratch;
use crate::executor::{Isolation, Ledger, Settings, digest_hex, run_session};
use crate::json_at::At;
use crate::os_names::symlink;
use crate::sim_error::SimError;

/// Writes `.agents/skills/<name>/SKILL.md` under `root` holding `text`.
fn put(root: &Path, name: &str, text: &[u8]) -> TestResult {
    let folder = root.join(".agents/skills").join(name);
    std::fs::create_dir_all(&folder)?;
    std::fs::write(folder.join("SKILL.md"), text)?;
    Ok(())
}

/// The names a session of `tenant` is sent, and the section of its task turn.
fn sent(
    ledger: &Ledger,
    tenant: &str,
    folder: &Path,
    home: Option<&Path>,
) -> TestResult<(Vec<String>, String)> {
    let loaded = load(ledger, tenant, folder, home)?;
    let mut names = Vec::new();
    for record in &loaded.record {
        let name = record.at("/name")?.as_str().ok_or("a name is text")?;
        names.push(name.to_owned());
    }
    Ok((names, loaded.section))
}

/// The `/skills` answer for `tenant`, with no home.
fn say(ledger: &Ledger, tenant: &str, folder: &Path, words: &str) -> TestResult<Vec<String>> {
    Ok(skills_command(ledger, tenant, folder, None, words)?)
}

/// What a tenant holding `held` off is sent and shown of the folder's `names`.
fn check_tenant(
    ledger: &Ledger,
    tenant: &str,
    folder: &Path,
    names: &[&str],
    held: &BTreeSet<&str>,
) -> TestResult {
    let (loaded, section) = sent(ledger, tenant, folder, None)?;
    let mut expected = Vec::new();
    let mut lines = Vec::new();
    for &name in names {
        let on = !held.contains(name);
        assert_eq!(
            section.contains(&format!("RULE-{name}")),
            on,
            "{tenant} {name}"
        );
        if on {
            expected.push(name);
        }
        let state = if on { "on" } else { "off" };
        lines.push(format!("{name}  {state}  (folder)"));
    }
    assert_eq!(loaded, expected, "{tenant}");
    assert_eq!(say(ledger, tenant, folder, "")?, lines, "{tenant}");
    Ok(())
}

/// One seeded run of on and off commands by two tenants, each step checked against
/// a reference set per tenant over a ledger opened anew; returns every step.
fn two_tenants(seed: u64) -> TestResult<Vec<String>> {
    const NAMES: [&str; 4] = ["a0", "a1", "a2", "a3"];
    const TENANTS: [&str; 2] = ["acme", "globex"];
    let state = scratch("larry-skills-two")?;
    let folder = scratch("larry-skills-two-work")?;
    for name in NAMES {
        put(&folder, name, format!("RULE-{name}").as_bytes())?;
    }
    let mut seeded = Seeded::from_seed(seed);
    let mut off: [BTreeSet<&str>; 2] = [BTreeSet::new(), BTreeSet::new()];
    let mut trace = Vec::new();
    for _ in 0..24 {
        let tenant = usize::try_from(seeded.below(2)?)?;
        let name = *NAMES
            .get(usize::try_from(seeded.below(4)?)?)
            .ok_or("a name drawn past the names")?;
        let who = *TENANTS.get(tenant).ok_or("a tenant drawn past two")?;
        let word = if seeded.below(2)? == 0 { "off" } else { "on" };
        let ledger = Ledger::open(&state)?;
        let answer = say(&ledger, who, &folder, &format!("{word} {name}"))?;
        assert_eq!(answer, [format!("{name} is {word}.")], "seed {seed}");
        let held = off.get_mut(tenant).ok_or("a tenant drawn past two")?;
        if word == "off" {
            held.insert(name);
        } else {
            held.remove(name);
        }
        for (held, who) in off.iter().zip(TENANTS) {
            check_tenant(&ledger, who, &folder, &NAMES, held)?;
        }
        trace.push(format!("{tenant} {word} {name} {off:?}"));
    }
    Ok(trace)
}

/// A skill one tenant turned off stays loaded for the other, across reopens, and
/// one seed gives one trace.
#[test]
fn sim_a_skill_off_for_one_tenant_stays_loaded_for_the_other() -> TestResult {
    for seed in 0..4 {
        let first = two_tenants(seed)?;
        assert_eq!(first, two_tenants(seed)?, "seed {seed}");
    }
    Ok(())
}

/// A folder holding one skill that loads and one of every kind that cannot.
fn hostile(folder: &Path, outside: &Path) -> TestResult {
    let skills = folder.join(".agents/skills");
    put(folder, "ok-1", b"KEPT")?;
    let long = "n".repeat(65);
    for bad in [
        "Upper",
        "-lead",
        "trail-",
        "two--hyphens",
        "esc\u{1b}[2J",
        &long,
    ] {
        // Windows lets no file name hold a control character.
        if cfg!(unix) || !bad.contains('\u{1b}') {
            put(folder, bad, b"SECRET")?;
        }
    }
    for empty in ["empty", "folder-file/SKILL.md", "linked-file"] {
        std::fs::create_dir_all(skills.join(empty))?;
    }
    put(folder, "latin", b"SECRET \xff")?;
    let over = usize::try_from(MAX_SKILL_BYTES)?.saturating_add(1);
    put(folder, "big", "x".repeat(over).as_bytes())?;
    put(outside, "far", b"SECRET")?;
    let far = outside.join(".agents/skills/far");
    for (from, to) in [
        (far.clone(), "linked"),
        (far.join("SKILL.md"), "linked-file/SKILL.md"),
    ] {
        symlink(from, skills.join(to))?;
    }
    std::fs::write(skills.join("README.md"), "a plain file is no skill")?;
    Ok(())
}

/// Every entry that cannot be loaded is listed with why and sends no byte, and a
/// name that is no skill name reaches the screen escaped and cut.
#[test]
fn sim_each_unloadable_skill_says_why() -> TestResult {
    let state = scratch("larry-skills-why")?;
    let folder = scratch("larry-skills-why-work")?;
    let outside = scratch("larry-skills-why-outside")?;
    hostile(&folder, &outside)?;
    let ledger = Ledger::open(&state)?;
    let long = "n".repeat(64);
    let refused = [
        ("-lead", "a bad name"),
        ("Upper", "a bad name"),
        ("big", "over 32 KiB"),
        ("empty", "no SKILL.md"),
        ("esc\\u{1b}[2J", "a bad name"),
        ("folder-file", "SKILL.md is not a file"),
        ("latin", "not UTF-8 text at byte 7"),
        ("linked", "a link"),
        ("linked-file", "a link"),
        (long.as_str(), "a bad name"),
        ("trail-", "a bad name"),
        ("two--hyphens", "a bad name"),
    ];
    let mut expected: Vec<String> = refused
        .iter()
        .filter(|&&(name, _)| cfg!(unix) || !name.starts_with("esc"))
        .map(|&(name, why)| format!("{name}  not loaded: {why}  (folder)"))
        .collect();
    expected.push(String::from("ok-1  on  (folder)"));
    expected.sort();
    let mut listed = say(&ledger, "acme", &folder, "")?;
    listed.sort();
    assert_eq!(listed, expected);
    let (names, section) = sent(&ledger, "acme", &folder, None)?;
    assert_eq!(names, ["ok-1"]);
    assert_eq!(
        section,
        "Skills (follow those that apply to the task):\n\
         <skill name=\"ok-1\" from=\"folder\">\nKEPT\n</skill>\n\n"
    );
    Ok(())
}

/// A linked `.agents` or skills directory is refused whole, a directory that is no
/// directory is unreadable, and a folder with none says where to put one.
#[test]
fn sim_a_refused_skills_directory_is_listed_and_read_nothing() -> TestResult {
    let state = scratch("larry-skills-dir")?;
    let ledger = Ledger::open(&state)?;
    let outside = scratch("larry-skills-dir-outside")?;
    put(&outside, "far", b"SECRET")?;
    for linked in [".agents", ".agents/skills"] {
        let folder = scratch("larry-skills-dir-linked")?;
        if linked == ".agents/skills" {
            std::fs::create_dir_all(folder.join(".agents"))?;
        }
        symlink(outside.join(linked), folder.join(linked))?;
        assert_eq!(
            say(&ledger, "acme", &folder, "")?,
            [".agents/skills  not loaded: a link  (folder)"],
            "{linked}"
        );
        assert_eq!(sent(&ledger, "acme", &folder, None)?.1, "", "{linked}");
    }
    let folder = scratch("larry-skills-dir-file")?;
    std::fs::create_dir_all(folder.join(".agents"))?;
    std::fs::write(folder.join(".agents/skills"), "not a directory")?;
    let listed = say(&ledger, "acme", &folder, "")?;
    assert!(
        matches!(
            listed.as_slice(),
            [line] if line.starts_with(".agents/skills  not loaded: unreadable: ")
                && line.ends_with("  (folder)")
        ),
        "{listed:?}"
    );
    let bare = scratch("larry-skills-dir-none")?;
    assert_eq!(
        say(&ledger, "acme", &bare, "")?,
        ["no skills; add .agents/skills/<name>/SKILL.md here or in your home."]
    );
    Ok(())
}

/// The person's entry beats the folder's of its name, loaded or not, so a
/// repository never replaces what the person wrote; without a home the folder's is
/// sent.
#[test]
fn sim_the_persons_skill_beats_the_folders() -> TestResult {
    let state = scratch("larry-skills-home")?;
    let folder = scratch("larry-skills-home-work")?;
    let home = scratch("larry-skills-home-person")?;
    put(&folder, "shared", b"FOLDER-SHARED")?;
    put(&folder, "taken", b"FOLDER-TAKEN")?;
    put(&home, "shared", b"MY-SHARED")?;
    std::fs::create_dir_all(home.join(".agents/skills/taken"))?;
    let ledger = Ledger::open(&state)?;

    let (names, section) = sent(&ledger, "acme", &folder, Some(&home))?;
    assert_eq!(names, ["shared"]);
    assert!(section.contains("from=\"yours\">\nMY-SHARED"), "{section}");
    assert!(!section.contains("FOLDER-"), "{section}");
    assert_eq!(
        skills_command(&ledger, "acme", &folder, Some(&home), "")?,
        [
            "shared  on  (yours)",
            "taken  not loaded: no SKILL.md  (yours)"
        ]
    );
    assert_eq!(sent(&ledger, "acme", &folder, None)?.0, ["shared", "taken"]);
    Ok(())
}

/// Each bound admits its limit and refuses one past it, and turning a skill off
/// makes room for the next.
#[test]
fn sim_each_skill_bound_admits_its_limit_and_no_more() -> TestResult {
    let state = scratch("larry-skills-bound")?;
    let ledger = Ledger::open(&state)?;

    let many = scratch("larry-skills-bound-count")?;
    for number in 0..=MAX_SKILLS {
        put(&many, &format!("s{number:02}"), b"x")?;
    }
    let (names, _) = sent(&ledger, "acme", &many, None)?;
    assert_eq!((names.len(), MAX_SKILLS), (32, 32));
    let last = say(&ledger, "acme", &many, "")?.pop();
    assert_eq!(
        last.as_deref(),
        Some("s32  not loaded: past the limit of 32 skills or 64 KiB  (folder)")
    );
    say(&ledger, "acme", &many, "off s00")?;
    let (names, _) = sent(&ledger, "acme", &many, None)?;
    assert_eq!(names.last().map(String::as_str), Some("s32"));

    let heavy = scratch("larry-skills-bound-bytes")?;
    let full = "x".repeat(usize::try_from(MAX_SKILL_BYTES)?);
    assert_eq!(full.len().saturating_mul(2), MAX_SENT_BYTES);
    for (name, text) in [("a", full.as_str()), ("b", full.as_str()), ("c", "x")] {
        put(&heavy, name, text.as_bytes())?;
    }
    assert_eq!(sent(&ledger, "acme", &heavy, None)?.0, ["a", "b"]);

    let crowded = scratch("larry-skills-bound-entries")?;
    for number in 0..MAX_ENTRIES {
        std::fs::create_dir_all(crowded.join(format!(".agents/skills/e{number}")))?;
    }
    assert_eq!(say(&ledger, "acme", &crowded, "")?.len(), 256);
    std::fs::create_dir_all(crowded.join(".agents/skills/one-more"))?;
    assert_eq!(
        say(&ledger, "acme", &crowded, "")?,
        [".agents/skills  not loaded: over 256 entries  (folder)"]
    );
    Ok(())
}

/// A tenant holds at most 256 names off, the next is refused and written nowhere,
/// and words the command does not take change nothing.
#[test]
fn sim_the_off_list_is_bounded_and_words_are_checked() -> TestResult {
    let state = scratch("larry-skills-off")?;
    let folder = scratch("larry-skills-off-work")?;
    put(&folder, "here", b"HERE")?;
    put(&folder, "gone", b"GONE")?;
    let ledger = Ledger::open(&state)?;
    assert_eq!(say(&ledger, "acme", &folder, "off gone")?, ["gone is off."]);
    std::fs::remove_dir_all(folder.join(".agents/skills/gone"))?;
    assert_eq!(say(&ledger, "acme", &folder, "on gone")?, ["gone is on."]);
    for words in ["off gone", "on gone"] {
        assert_eq!(
            say(&ledger, "acme", &folder, words)?,
            ["no skill named gone; /skills lists them."],
            "{words}"
        );
    }
    for words in ["off", "on", "toggle here", "off here now"] {
        assert_eq!(
            say(&ledger, "acme", &folder, words)?,
            ["use /skills, /skills on <name> or /skills off <name>."],
            "{words}"
        );
    }
    assert_eq!(ledger.skills_off("acme")?, BTreeSet::new());

    for number in 0..MAX_OFF {
        assert!(ledger.turn_skill_off("acme", &format!("n{number}"), MAX_OFF)?);
    }
    assert_eq!(
        say(&ledger, "acme", &folder, "off here")?,
        ["256 skills are already off; turn one on first."]
    );
    assert!(ledger.turn_skill_off("acme", "n0", MAX_OFF)?, "already off");
    assert_eq!(ledger.skills_off("acme")?.len(), 256);
    assert_eq!(
        say(&ledger, "globex", &folder, "off here")?,
        ["here is off."]
    );
    Ok(())
}

/// A store left by the build before this one gains the table on its next open: the
/// step is the twenty-first, and the steps are positional.
#[test]
fn sim_a_store_from_before_skills_gains_the_table() -> TestResult {
    let state = scratch("larry-skills-migrate")?;
    drop(Ledger::open(&state)?);
    let before = lgwks_deps::sqlite::open(&state.join("executor.db"))?;
    // A store at the twentieth step holds none of the later steps' tables: drop the run
    // evidence a newer build added (larry#502), then let the open run them again.
    before.execute_batch(
        "DROP TABLE skills_off; \
         DROP TRIGGER evidence_added; DROP TRIGGER evidence_removed; \
         DROP INDEX run_evidence_tenant; DROP TABLE run_evidence; DROP TABLE evidence_usage; \
         ALTER TABLE tenant_command_limits DROP COLUMN evidence_rows; \
         ALTER TABLE tenant_command_limits DROP COLUMN evidence_mib; \
         ALTER TABLE tenant_command_limits DROP COLUMN evidence_days; \
         PRAGMA user_version = 20;",
    )?;
    drop(before);
    let ledger = Ledger::open(&state)?;
    assert!(ledger.turn_skill_off("acme", "beta", MAX_OFF)?);
    assert_eq!(
        ledger.skills_off("acme")?,
        BTreeSet::from([String::from("beta")])
    );
    Ok(())
}

/// The variables a state directory at `state` is read with, plus `extra`. The
/// start names the key file beside its own tree (larry#913).
fn read_over(
    state: &Path,
    extra: &[(&str, &str)],
) -> Result<impl Fn(&str) -> Option<String> + Clone + Send + Sync + 'static, SimError> {
    let mut table: Vec<(String, String)> = extra
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    table.push((String::from("LARRY_STATE_DIR"), state.display().to_string()));
    table.push((String::from("PATH"), String::from("/usr/bin:/bin")));
    table.push((
        String::from("LARRY_JOURNAL_KEY_FILE"),
        crate::executor::sim_tree::key_file(state)?
            .display()
            .to_string(),
    ));
    Ok(move |name: &str| {
        table
            .iter()
            .find(|entry| entry.0 == name)
            .map(|entry| entry.1.clone())
    })
}

/// Only a local door has a person beside it, so only it reads their home.
#[test]
fn sim_only_a_local_door_reads_the_persons_home() -> TestResult {
    let state = scratch("larry-skills-door")?;
    let home = state.join("person");
    let named = home.display().to_string();
    let table = read_over(&state, &[("HOME", &named)])?;
    let local = Settings::from_env(table.clone())?;
    assert_eq!(local.skills_home(), Some(home.as_path()));
    assert_eq!(Settings::remote_from_env(table)?.skills_home(), None);
    let unset = Settings::from_env(read_over(&state, &[("HOME", "")])?)?;
    assert_eq!(unset.skills_home(), None);
    Ok(())
}

/// A session sends the skills in its task turn, ahead of the task, with the
/// configured key masked, and its report names each by source and digest; one with
/// no skill says nothing of them.
#[test]
fn sim_a_session_sends_its_skills_and_names_them_in_the_report() -> TestResult {
    const KEY: &str = "sim-secret-never-printed";
    const POLICY: &str = "file.read,file.write,process.spawn,model.invoke,model.command,net.egress";
    let state = scratch("larry-skills-session")?;
    let text = format!("ALPHA-RULE and {KEY}");
    for with in [true, false] {
        let work = scratch("larry-skills-session-work")?;
        if with {
            put(&work, "alpha", text.as_bytes())?;
        }
        let gateway = StubGateway::bind()?;
        let settings = Settings::from_env(read_over(
            &state,
            &[
                ("LARRY_POLICY", POLICY),
                ("LARRY_MODEL_URL", gateway.url()),
                ("LARRY_MODEL", "sim-skills"),
                ("LARRY_MODEL_KEY", KEY),
                ("LARRY_MODEL_ATTEMPTS", "1"),
            ],
        )?)?;
        let mut observer = Scripted::new(Vec::new());
        let replies = vec![Reply::Said(String::from("{\"done\":\"ok\"}"))];
        let (ended, requests) = gateway.serve_while(replies, || {
            Ok(run_session(
                "THE-TASK",
                &work,
                &settings,
                Isolation::Host,
                &mut observer,
            )?)
        })?;
        let request = requests.first().ok_or("one request")?.to_string();
        let report = ended.report.json();
        if with {
            let rule = request.find("ALPHA-RULE").ok_or("the skill is sent")?;
            let task = request.find("THE-TASK").ok_or("the task is sent")?;
            assert!(rule < task, "{request}");
            assert!(!request.contains(KEY), "{request}");
            let digest = digest_hex(text.as_bytes());
            assert_eq!(
                report.at("/session/skills")?,
                &json!([{"name": "alpha", "source": "folder", "digest": digest}])
            );
        } else {
            assert!(!request.contains("Skills ("), "{request}");
            assert!(report.at("/session/skills").is_err(), "{report:?}");
        }
    }
    Ok(())
}
