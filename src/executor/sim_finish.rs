//! Seeded simulations of the verification gate (larry#559, ADR 0268). Each seed drives a
//! session of commands that pass or fail, edits and finishes, some identical and some
//! not. Every verdict the gate gives is checked against an independent rule that reads
//! the whole history at once, rather than the gate's running state. Same seed, same
//! verdicts.
//!
//! Sources: larry#271 (a model that edits after its last check is refused, a model that
//! never checks cannot finish), CWE-693 (a protection the protected party can lift).

use lgwks_std::seeded::Seeded;

use super::{Finish, Gate, Verdict};
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds the generated simulation runs.
const SEEDS: u64 = 512;

/// Commands a generated session draws from; the first two are the checks finishes name.
const COMMANDS: [&str; 4] = ["cargo test", "make check", "ls", "cat out.txt"];

/// Artifact paths a generated finish draws from; `gone.txt` is never present.
const PATHS: [&str; 3] = ["out.txt", "src/lib.rs", "gone.txt"];

/// One event of a generated session.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    /// A command ran; whether it passed.
    Command(&'static str, bool),
    /// An edit or patch landed.
    Change,
    /// The model asked to finish.
    Finish(Finish),
}

/// A generated finish.
fn finish(rng: &mut Seeded) -> Result<Finish, SimError> {
    let check = COMMANDS
        .get(rng.index(2)?)
        .ok_or(SimError::Missing("check"))?;
    let mut artifacts = Vec::new();
    for _ in 0..rng.below(3)? {
        artifacts.push(
            (*PATHS
                .get(rng.index(PATHS.len())?)
                .ok_or(SimError::Missing("path"))?)
            .to_owned(),
        );
    }
    Ok(Finish {
        summary: String::from("done"),
        check: (*check).to_owned(),
        artifacts,
    })
}

/// The finish at `at` of `history`, if that event is one.
fn asked_at(history: &[Event], at: usize) -> Option<&Finish> {
    match *history.get(at)? {
        Event::Finish(ref asked) => Some(asked),
        Event::Command(..) | Event::Change => None,
    }
}

/// The kind of verdict the reference rule expects for the finish at `at`, read from the
/// whole history: `refused`, `checklist` or `finished`.
fn expected(history: &[Event], at: usize) -> &'static str {
    let (Some(asked), Some(before)) = (asked_at(history, at), history.get(..at)) else {
        return "none";
    };
    let last_command = before
        .iter()
        .rposition(|event| matches!(*event, Event::Command(..)));
    let holds = match last_command.and_then(|index| before.get(index).map(|event| (index, event))) {
        Some((index, &Event::Command(command, passed))) => {
            command == asked.check
                && passed
                && !before
                    .iter()
                    .skip(index)
                    .any(|event| *event == Event::Change)
                && asked.artifacts.iter().all(|path| path != "gone.txt")
        }
        _ => false,
    };
    if !holds {
        return "refused";
    }
    let repeat = at > 0
        && asked_at(history, at.saturating_sub(1)) == Some(asked)
        && expected(history, at.saturating_sub(1)) == "checklist";
    if repeat { "finished" } else { "checklist" }
}

/// For every seed, each verdict the gate gives equals the reference rule. A session that
/// changed a file after its last check, or never ran the check, never finishes, and a
/// finish ends only on its identical repeat.
#[test]
fn sim_finish_verdicts_equal_the_whole_history_rule() -> TestResult {
    let present = |path: &str| path != "gone.txt";
    let mut finished = 0_u32;
    let mut refused = 0_u32;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let mut gate = Gate::default();
        let mut history = Vec::new();
        for step in 0..60_usize {
            let event = match rng.below(10)? {
                0..=3 => {
                    let command = *COMMANDS.get(rng.index(COMMANDS.len())?).ok_or("command")?;
                    Event::Command(command, rng.below(4)? != 0)
                }
                4 => Event::Change,
                // Half of the finishes repeat the last one, so the checklist is answered.
                _ => match history.iter().rev().find_map(|event| {
                    if let Event::Finish(ref last) = *event {
                        Some(last.clone())
                    } else {
                        None
                    }
                }) {
                    Some(last) if rng.below(2)? == 0 => Event::Finish(last),
                    _ => Event::Finish(finish(&mut rng)?),
                },
            };
            // Each event is its own model reply here; one reply's batch is tested below.
            gate.replied();
            history.push(event.clone());
            match event {
                Event::Command(command, passed) => {
                    let failed = (!passed).then(|| String::from("exited 1"));
                    gate.command(step, command, failed);
                }
                Event::Change => gate.changed(step, "src/lib.rs"),
                Event::Finish(ref asked) => {
                    let verdict = gate.judge(asked, &present);
                    let at = history.len().saturating_sub(1);
                    assert_eq!(
                        verdict.status(),
                        match expected(&history, at) {
                            "finished" => "finished",
                            "checklist" => "checklist",
                            _ => "refused",
                        },
                        "seed {seed} step {step}: {verdict:?} after {history:?}"
                    );
                    match verdict {
                        Verdict::Accepted { ref check, .. } => {
                            assert_eq!(*check, asked.check, "seed {seed}: the named check");
                            finished = finished.saturating_add(1);
                            break;
                        }
                        Verdict::Refused(_) => refused = refused.saturating_add(1),
                        Verdict::Checklist(_) => {}
                    }
                }
            }
        }
    }
    assert!(
        finished > 0 && refused > 0,
        "both verdicts were reached: {finished} {refused}"
    );
    Ok(())
}

/// Each refusal names the failing condition and the way forward; an edit after the
/// checklist voids it; the checklist names the check and its step.
#[test]
fn each_refusal_names_its_condition_and_a_change_voids_the_checklist() {
    let present = |path: &str| path != "gone.txt";
    let asked = Finish {
        summary: String::from("s"),
        check: String::from("cargo test"),
        artifacts: vec![String::from("out.txt")],
    };
    let mut gate = Gate::default();
    let said = |verdict: Verdict| match verdict {
        Verdict::Refused(text) | Verdict::Checklist(text) => text,
        Verdict::Accepted { check, step } => format!("accepted {check} {step}"),
    };
    assert!(said(gate.judge(&asked, &present)).contains("no command has run; run `cargo test`"));
    gate.command(1, "ls", None);
    assert!(
        said(gate.judge(&asked, &present))
            .contains("was \"ls\", not the check \"cargo test\" byte for byte")
    );
    gate.command(2, "cargo test", Some(String::from("exited 101")));
    assert!(said(gate.judge(&asked, &present)).contains("at step 2 exited 101; make it pass"));
    gate.command(3, "cargo test", None);
    gate.changed(4, "src/lib.rs");
    assert!(
        said(gate.judge(&asked, &present))
            .contains("src/lib.rs changed at step 4, after the check at step 3")
    );
    gate.command(5, "cargo test", None);
    let missing = Finish {
        artifacts: vec![String::from("gone.txt")],
        ..asked.clone()
    };
    assert!(
        said(gate.judge(&missing, &present)).contains("no regular file in the folder at gone.txt")
    );
    assert!(
        said(gate.judge(&asked, &present))
            .contains("passed at step 5 after your last change; present: out.txt")
    );
    gate.changed(6, "out.txt");
    assert!(
        matches!(gate.judge(&asked, &present), Verdict::Refused(_)),
        "the edit voided the checklist and the check"
    );
    gate.command(7, "cargo test", None);
    assert!(matches!(
        gate.judge(&asked, &present),
        Verdict::Checklist(_)
    ));
    let reworded = Finish {
        summary: String::from("other"),
        ..asked.clone()
    };
    assert!(
        matches!(gate.judge(&reworded, &present), Verdict::Checklist(_)),
        "a different finish is a first one"
    );
    gate.replied();
    assert!(matches!(
        gate.judge(&reworded, &present),
        Verdict::Accepted { step: 7, .. }
    ));
}

/// A finish repeated in the reply that asked for its checklist is a checklist again:
/// the model must read the checklist and the check's output first. A check that
/// cannot fail is refused by name, however it passed.
#[test]
fn one_reply_cannot_finish_twice_and_a_vacuous_check_is_refused() -> TestResult {
    let present = |_: &str| true;
    let asked = |check: &str| Finish {
        summary: String::from("s"),
        check: check.to_owned(),
        artifacts: Vec::new(),
    };
    let mut gate = Gate::default();
    gate.replied();
    gate.command(0, "cargo test", None);
    let check = asked("cargo test");
    assert!(matches!(
        gate.judge(&check, &present),
        Verdict::Checklist(_)
    ));
    assert!(
        matches!(gate.judge(&check, &present), Verdict::Checklist(_)),
        "the same reply"
    );
    gate.replied();
    assert!(matches!(
        gate.judge(&check, &present),
        Verdict::Accepted { step: 0, .. }
    ));
    for (vacuous, why) in [
        ("true", "does nothing"),
        (" exit  0 ", "does nothing"),
        ("echo tests pass", "only prints"),
        ("cargo test || true", "ends by passing whatever came before"),
        ("cargo test;true", "ends by passing whatever came before"),
        ("cargo test &", "sends its command to the background"),
        (
            "cargo test 2>&1 | tail -n 30",
            "exits as its last filter does",
        ),
        ("cargo test | tee test.log", "exits as its last filter does"),
        (
            "cargo test || echo failed",
            "ends by passing whatever came before",
        ),
        ("false;exit 0", "ends by passing whatever came before"),
        ("/bin/true", "does nothing"),
    ] {
        let mut gate = Gate::default();
        gate.replied();
        gate.command(0, vacuous, None);
        match gate.judge(&asked(vacuous), &present) {
            Verdict::Refused(ref text) => assert!(text.contains(why), "{vacuous}: {text}"),
            ref other @ (Verdict::Checklist(_) | Verdict::Accepted { .. }) => {
                return Err(format!("{vacuous}: {other:?}").into());
            }
        }
    }
    for real in [
        "make check && cargo test",
        "echo 3 | ./solve | grep -qx 9",
        "printf 'a\nb\n' | ./wc_lines | grep -qx 2",
        "echo ok > /dev/null && cargo test",
        "cargo test # || true",
        "set -o pipefail; cargo test 2>&1 | tail -n 5",
        "cargo build && cargo test -- --nocapture",
        "[ \"$(./prog < in.txt | wc -l)\" -eq 3 ]",
        "test $(ls out | wc -l) -eq 3",
        "[ \"$(cd out; echo 1)\" = 1 ]",
        "cargo test | grep -q 'ok|passed'",
        "./check 'x | tail'",
    ] {
        let mut gate = Gate::default();
        gate.replied();
        gate.command(0, real, None);
        assert!(
            matches!(gate.judge(&asked(real), &present), Verdict::Checklist(_)),
            "{real} is a real check"
        );
    }
    Ok(())
}

/// Adversarial bypasses of `vacuous`: trailing semicolons, newline separators, quoted `#`,
/// fake `pipefail` substrings, backslash escapes and subshell/brace wrappers are all refused,
/// while real checks with `set -o pipefail` or quoted metacharacters still pass (larry#958).
#[test]
fn sim_vacuous_refuses_adversarial_bypasses() -> TestResult {
    let present = |_: &str| true;
    let asked = |check: &str| Finish {
        summary: String::from("s"),
        check: check.to_owned(),
        artifacts: Vec::new(),
    };
    for bypass in [
        "true;",
        "echo ok;",
        "cargo test || true;",
        "cargo test; echo done;",
        "cargo test | tail -n 5;",
        "cargo test\ntrue",
        "cargo test\necho ok",
        "cargo test \" #not-a-comment\" || true",
        "cargo test ' #also-quoted' | tail -n 5",
        "cargo test \" #bg\" &",
        "cargo test pipefail | tail -n 10",
        "cargo test --filter pipefail | head -n 5",
        "echo pipefail && cargo test | tee out.log",
        "cargo test || \\true",
        "cargo test || (true)",
        "cargo test || { true; }",
        "cargo test || exit 0;",
        "cargo test || true # trailing comment",
    ] {
        let mut gate = Gate::default();
        gate.replied();
        gate.command(0, bypass, None);
        assert!(
            matches!(gate.judge(&asked(bypass), &present), Verdict::Refused(_)),
            "bypass must be refused: {bypass:?}"
        );
    }
    for legitimate in [
        "set -o pipefail; cargo test | tail -n 5",
        "set -euo pipefail\ncargo test | head -n 20",
        "set -o errexit -o pipefail && cargo test | tee run.log",
        "cargo test -- 'a; true'",
        "cargo test -- \"x\ntrue\"",
        "cargo test # || true",
        "cargo test\ncargo clippy",
    ] {
        let mut gate = Gate::default();
        gate.replied();
        gate.command(0, legitimate, None);
        assert!(
            matches!(
                gate.judge(&asked(legitimate), &present),
                Verdict::Checklist(_)
            ),
            "legitimate check must pass: {legitimate:?}"
        );
    }
    let wrappers = [
        "true",
        "true;",
        "\\true",
        "(true)",
        "{ true; }",
        "exit 0",
        "echo ok",
    ];
    let separators = [" || ", "; ", "\n", " \" #x\" || "];
    for seed in 0..128_u64 {
        let mut rng = Seeded::from_seed(seed);
        let separator = *separators
            .get(rng.index(separators.len())?)
            .ok_or("separator")?;
        let wrapper = *wrappers.get(rng.index(wrappers.len())?).ok_or("wrapper")?;
        let trailing = if rng.below(2)? == 0 { ";" } else { "" };
        let crafted = format!("cargo test{separator}{wrapper}{trailing}");
        let mut gate = Gate::default();
        gate.replied();
        gate.command(0, &crafted, None);
        assert!(
            matches!(gate.judge(&asked(&crafted), &present), Verdict::Refused(_)),
            "seed {seed}: crafted bypass must be refused: {crafted:?}"
        );
    }
    Ok(())
}
