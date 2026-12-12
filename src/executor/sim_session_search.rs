//! A search, a ranged read and an edit through a whole session (larry#948, ADR 0267):
//! `grep` finds the line, `read` with an offset shows that window numbered under the
//! whole file's digest, and an `edit` that names that digest lands. The person is
//! asked once for each step, a search counts as a read, and the sealed report keeps
//! the counts and never a matched line. Both protocols, the JSON reply and the native
//! tool call, show the same text. Sources: opencode `read` (offset and limit),
//! Claude Code `Grep`, CWE-770 (every bound holds).

#![cfg(test)]

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::super::super::super::sim_gateway::{Reply, Scripted, TestResult};
use super::super::super::Approval;
use super::super::{HOST_POLICY, member, session_in};
use super::call;

/// A source file of `lines` numbered lines with one marked line at `marked`.
fn source(lines: usize, marked: usize) -> String {
    (1..=lines)
        .map(|line| {
            if line == marked {
                String::from("fn needle_target() {}\n")
            } else {
                format!("// filler line {line}\n")
            }
        })
        .collect()
}

/// For every seed and both protocols, grep names the marked line, a read from that
/// line shows it numbered with the file's digest, and an edit naming that digest
/// changes it; the report keeps the grep's counts and not its text.
#[test]
fn sim_search_a_grep_a_window_and_an_edit_land_in_one_session() -> TestResult {
    for seed in 0..4_u64 {
        let mut rng = Seeded::from_seed(seed);
        let lines = usize::try_from(rng.below(3000)?)?.saturating_add(500);
        let marked = usize::try_from(rng.below(u64::try_from(lines)?)?)?.saturating_add(1);
        let body = source(lines, marked);
        let digest = lgwks_std::hash::blake3(body.as_bytes()).to_hex();
        let grep = json!({"pattern": "needle_\\w+", "include": "*.rs"});
        let read = json!({"path": "src/big.rs", "offset": marked, "limit": 3});
        let edit = json!({"path": "src/big.rs", "old": "fn needle_target() {}",
                          "new": "fn needle_found() {}", "expect_digest": digest});
        let mut seen = Vec::new();
        for native in [false, true] {
            let replies = if native {
                vec![
                    call("grep", &grep),
                    call("glob", &json!({"pattern": "**/*.rs"})),
                    call("read", &read),
                    call("edit", &edit),
                    call("done", &json!({"summary": "renamed"})),
                ]
            } else {
                vec![
                    Reply::from(json!({"grep": grep}).to_string()),
                    Reply::from(json!({"glob": "**/*.rs"}).to_string()),
                    Reply::from(json!({"read": read}).to_string()),
                    Reply::from(json!({"edit": edit}).to_string()),
                    Reply::from(json!({"done": "renamed"}).to_string()),
                ]
            };
            let approvals = vec![Approval::Run; 4];
            let ran = session_in(
                "sim-search-session",
                replies,
                Scripted::new(approvals),
                HOST_POLICY,
                |work| {
                    std::fs::create_dir_all(work.join("src"))?;
                    std::fs::write(work.join("src/big.rs"), &body)?;
                    std::fs::write(work.join("notes.txt"), "needle_target in prose\n")?;
                    Ok(())
                },
            )?;
            let shown = &ran.observer.observations;
            let found = shown.first().ok_or("the grep was observed")?;
            assert!(
                found.contains("1 matching lines in 1 files")
                    && found.contains(&format!("src/big.rs:{marked}: fn needle_target() {{}}")),
                "seed {seed}: the grep names the line and keeps to *.rs: {found}"
            );
            let listed = shown.get(1).ok_or("the glob was observed")?;
            assert!(
                listed.contains("1 files match") && listed.contains("\nsrc/big.rs"),
                "seed {seed}: {listed}"
            );
            let window = shown.get(2).ok_or("the read was observed")?;
            assert!(
                window.contains(&format!("digest {digest}")),
                "seed {seed}: the whole file's digest"
            );
            assert!(
                window.contains(&format!("{marked:>6}\tfn needle_target() {{}}")),
                "seed {seed}: the line, numbered: {window}"
            );
            let edited = shown.get(3).ok_or("the edit was observed")?;
            assert!(
                edited.contains(&format!("digest {digest} ->")),
                "seed {seed}: {edited}"
            );
            assert_eq!(
                ran.observer.passed,
                vec![true; 4],
                "seed {seed}: every step passed"
            );
            assert_eq!(
                member(&ran, "/session/reads")?,
                &json!(3),
                "seed {seed}: searches count as reads"
            );
            assert_eq!(member(&ran, "/session/edits")?, &json!(1), "seed {seed}");
            let changes = member(&ran, "/changes")?.as_array().ok_or("changes")?;
            let kept = changes.first().ok_or("the grep's record")?;
            assert_eq!(kept.get("kind"), Some(&json!("grep")), "seed {seed}");
            assert_eq!(kept.get("matches"), Some(&json!(1)), "seed {seed}");
            assert!(
                !kept.to_string().contains("fn needle_target"),
                "seed {seed}: no matched text kept"
            );
            assert_eq!(
                changes.get(2).and_then(|read| read.get("offset")),
                Some(&json!(marked))
            );
            seen.push(shown.clone());
        }
        assert_eq!(
            seen.first(),
            seen.get(1),
            "seed {seed}: one text, both protocols"
        );
    }
    Ok(())
}

/// A search the person declines runs nothing and the model is told; a search the
/// model cannot ask (a path out of the tree) is refused by its reason and the
/// session goes on.
#[test]
fn a_declined_or_outside_search_runs_nothing_and_the_session_goes_on() -> TestResult {
    let replies = vec![
        Reply::from(json!({"grep": {"pattern": "a"}}).to_string()),
        Reply::from(json!({"glob": {"pattern": "*", "path": "../"}}).to_string()),
        Reply::from(json!({"done": "stopped"}).to_string()),
    ];
    let ran = session_in(
        "sim-search-declined",
        replies,
        Scripted::new(vec![Approval::Decline, Approval::Run]),
        HOST_POLICY,
        |work| Ok(std::fs::write(work.join("a.txt"), "a\n")?),
    )?;
    let refused = ran
        .observer
        .observations
        .first()
        .ok_or("the outside glob was observed")?;
    assert!(
        refused.contains("is not a repo-relative path beneath the folder"),
        "{refused}"
    );
    assert_eq!(
        ran.observer.passed,
        vec![false],
        "only the approved search ran, and was refused"
    );
    assert_eq!(member(&ran, "/session/stop")?, &json!("end_turn"));
    let _: &Value = member(&ran, "/session/reads")?;
    Ok(())
}
