//! The verification gate through a whole session (larry#559, ADR 0268): a `finish`
//! before any check, after an edit that followed the check and with a missing artifact
//! is each refused by its exact condition; the check run last passes, the first good
//! `finish` answers a checklist and the same `finish` again ends the session sealed
//! verified with the check and its step. `done` ends sealed unverified, and a failing
//! check is never accepted. Both protocols show the same text. Sources: Meta-Harness
//! (a second `task_complete`), Codelia (UNVERIFIED); Codex, opencode and gemini-cli end
//! on the model's word alone (read 2026-12-12).

#![cfg(test)]

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::super::super::super::sim_gateway::{Reply, Scripted, TestResult};
use super::super::super::Approval;
use super::super::{HOST_POLICY, Ran, member, session_in};
use super::{call, completion};

/// One step as both protocols carry it: the native tool and its arguments, and the
/// JSON reply.
fn both(tool: &str, arguments: &Value, reply: &Value) -> (Reply, Reply) {
    (call(tool, arguments), Reply::from(reply.to_string()))
}

/// A `finish` of `check` naming `artifacts`, in both protocols.
fn finish(check: &str, artifacts: &[&str]) -> (Reply, Reply) {
    let arguments = json!({"summary": "the file is final", "check": check, "artifacts": artifacts});
    both("finish", &arguments, &json!({"finish": arguments}))
}

/// A command, in both protocols.
fn command(text: &str) -> (Reply, Reply) {
    both(
        "shell",
        &json!({"command": text}),
        &json!({"command": text}),
    )
}

/// For every seed and both protocols, each early `finish` is refused by its own
/// condition, the confirmed `finish` ends the session verified with the check's step,
/// and the report keeps every verdict.
#[test]
fn sim_finish_ends_a_session_only_on_a_passing_check_run_last() -> TestResult {
    for seed in 0..4_u64 {
        let mut rng = Seeded::from_seed(seed);
        let word = format!("w{}", rng.below(1_000_000)?);
        let before = format!("draft {word}\n");
        let digest = lgwks_std::hash::blake3(before.as_bytes()).to_hex();
        let check = format!("grep -q {word} out.txt");
        let edit = json!({"path": "out.txt", "old": format!("draft {word}"),
                          "new": format!("final{word}"), "expect_digest": digest});
        let script = [
            finish(&check, &["out.txt"]),
            command(&check),
            both("edit", &edit, &json!({"edit": edit})),
            finish(&check, &["out.txt"]),
            command(&check),
            finish(&check, &["out.txt", "missing.txt"]),
            finish(&check, &["out.txt"]),
            finish(&check, &["out.txt"]),
        ];
        let mut seen = Vec::new();
        for native in [false, true] {
            let replies = script
                .iter()
                .map(|pair| {
                    if native {
                        pair.0.clone()
                    } else {
                        pair.1.clone()
                    }
                })
                .collect();
            let ran = session_in(
                "sim-finish-session",
                replies,
                Scripted::new(vec![Approval::Run; 3]),
                HOST_POLICY,
                |work| Ok(std::fs::write(work.join("out.txt"), &before)?),
            )?;
            let shown = &ran.observer.observations;
            let said = |at: usize, text: &str| {
                shown
                    .get(at)
                    .is_some_and(|observed| observed.contains(text))
            };
            assert!(
                said(0, "finish refused: no command has run"),
                "seed {seed}: {shown:?}"
            );
            assert!(
                said(1, "exit status 0"),
                "seed {seed}: the check passes before the edit"
            );
            assert!(
                said(3, "out.txt changed at step") && said(3, "run the check again"),
                "seed {seed}: {shown:?}"
            );
            assert!(
                said(4, "exit status 0"),
                "seed {seed}: the check passes after the edit"
            );
            assert!(
                said(5, "no regular file in the folder at missing.txt"),
                "seed {seed}"
            );
            assert!(
                said(6, "call finish again with the same arguments"),
                "seed {seed}"
            );
            assert_eq!(
                shown.len(),
                7,
                "seed {seed}: the second finish ends, unanswered"
            );
            assert_eq!(
                ran.observer.passed,
                [false, true, true, false, true, false, true],
                "seed {seed}"
            );
            assert_eq!(
                ran.observer.messages.last().map(String::as_str),
                Some("the file is final")
            );
            sealed(&ran, seed, &check)?;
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

/// A check that fails is refused however often it is asked, a command between the
/// checklist and the repeat voids it, and `done` ends the session sealed unverified.
#[test]
fn a_failing_check_never_finishes_and_done_is_sealed_unverified() -> TestResult {
    let replies = vec![
        Reply::from(json!({"command": "false"}).to_string()),
        Reply::from(json!({"finish": {"summary": "s", "check": "false"}}).to_string()),
        Reply::from(json!({"finish": {"summary": "s", "check": "false"}}).to_string()),
        Reply::from(json!({"command": "test -d ."}).to_string()),
        Reply::from(json!({"finish": {"summary": "s", "check": "test -d ."}}).to_string()),
        Reply::from(json!({"command": "test -d ."}).to_string()),
        Reply::from(json!({"finish": {"summary": "s", "check": "test -d ."}}).to_string()),
        Reply::from(json!({"done": "gave up"}).to_string()),
    ];
    let ran = session_in(
        "sim-finish-unverified",
        replies,
        Scripted::new(vec![Approval::Run; 3]),
        HOST_POLICY,
        |_| Ok(()),
    )?;
    let shown = &ran.observer.observations;
    for at in [1, 2] {
        assert!(
            shown
                .get(at)
                .is_some_and(|observed| observed.contains("the check `false` at step")
                    && observed.contains("exited 1; make it pass")),
            "{shown:?}"
        );
    }
    let checklists = shown
        .iter()
        .filter(|observed| observed.contains("call finish again"))
        .count();
    assert_eq!(
        checklists, 2,
        "the command voided the first checklist: {shown:?}"
    );
    assert_eq!(member(&ran, "/session/stop")?, &json!("end_turn"));
    assert_eq!(
        member(&ran, "/session/verification")?,
        &json!({"verified": false})
    );
    Ok(())
}

/// The sealed report of the verified journey of `seed`: it ended at the model's turn,
/// verified by `check` at step 4, where it ran last, and keeps each finish's verdict in order.
fn sealed(ran: &Ran, seed: u64, check: &str) -> TestResult {
    assert_eq!(member(ran, "/session/stop")?, &json!("end_turn"));
    assert_eq!(
        member(ran, "/session/verification")?,
        &json!({"verified": true, "check": check, "step": 4}),
        "seed {seed}: sealed verified with the check that ran last"
    );
    let verdicts: Vec<&Value> = member(ran, "/changes")?
        .as_array()
        .ok_or("changes")?
        .iter()
        .filter(|record| record.get("kind") == Some(&json!("finish")))
        .filter_map(|record| record.get("verdict"))
        .collect();
    let want = ["refused", "refused", "refused", "checklist", "finished"].map(Value::from);
    assert_eq!(verdicts, want.iter().collect::<Vec<_>>(), "seed {seed}");
    Ok(())
}

/// One reply that runs the check and calls finish twice does not end the session: the
/// repeat in the same reply is a checklist again, since the model has read neither the
/// check's output nor the checklist. The next reply's finish ends it verified.
#[test]
fn one_reply_that_checks_and_finishes_twice_does_not_end_verified() -> TestResult {
    let arguments = json!({"summary": "the file is final", "check": "grep -q final out.txt"});
    let finish = arguments.to_string();
    let shell = json!({"command": "grep -q final out.txt"}).to_string();
    let replies = vec![
        completion(
            &[
                ("shell", shell),
                ("finish", finish.clone()),
                ("finish", finish),
            ],
            "tool_calls",
        ),
        call("finish", &arguments),
    ];
    let ran = session_in(
        "sim-finish-batch",
        replies,
        Scripted::new(vec![Approval::Run]),
        HOST_POLICY,
        |work| Ok(std::fs::write(work.join("out.txt"), "final\n")?),
    )?;
    assert_eq!(ran.requests.len(), 2, "the session asked the model again");
    let shown = &ran.observer.observations;
    let checklists = shown
        .iter()
        .filter(|observed| observed.contains("call finish again"))
        .count();
    assert_eq!(checklists, 2, "both finishes of the first reply: {shown:?}");
    assert_eq!(
        member(&ran, "/session/verification")?,
        &json!({"verified": true, "check": "grep -q final out.txt", "step": 0}),
    );
    Ok(())
}
