//! The pinned block of auto-compaction (larry#272, ADR 0240), driven by seeds: the facts of
//! an early turn are in the request at turn 200, every list keeps its bound, a passed check
//! closes its failure, and a window below the block is a typed refusal. Sources: Codex
//! `compact_retained_tool_outputs`, CWE-770 (every bound holds).

#![cfg(test)]

use lgwks_std::seeded::Seeded;

use super::super::{Answer, Conversation, MAX_OPEN_FAILURES, MAX_PINNED_PATHS, Overflow};
use super::{SYSTEM, TestResult, client, upto};

/// Turn `turn` of a long build session: the reply that asked for `command`, a plain
/// command with no quote in it, and what answered it, a cut 8 KiB view whose status names
/// the ref of a 1 MiB output.
fn cut_turn(rng: &mut Seeded, turn: usize, command: &str, code: u64) -> (String, Answer) {
    let reply = format!("{{\"command\":\"{command}\"}}");
    let status = format!(
        "exit status {code} (a stream over 8192 bytes was cut in the middle); the whole output, \
         1048576 bytes, is kept as ref {:016x}: read_output shows any range",
        rng.next_u64()
    );
    let output = format!("stdout:\n{}\nstderr:\n", "o".repeat(8_192));
    let answer = Answer::Observed {
        step: turn,
        command: command.to_owned(),
        status,
        output: Some(output),
    };
    (reply, answer)
}

/// Over 200 turns of 1 MiB outputs shown cut, every request stays in its window, and the
/// file changed at turn 3 and the check that failed at turn 5 and never passed are in the
/// request at turn 200, after their turns were folded and their record lines dropped
/// (larry#272): the pinned block outlives the record bound.
#[test]
fn sim_compaction_pins_turn_three_facts_to_turn_two_hundred() -> TestResult {
    for seed in 0..8_u64 {
        let mut rng = Seeded::from_seed(seed);
        let window = 16_384_usize.saturating_add(upto(&mut rng, 32_769)?);
        let model = client(window)?;
        let task = String::from("Task: make the pinned test pass");
        let mut conversation = Conversation::new(SYSTEM, task, model.request_bound());
        let path = format!("src/pinned_{seed}.rs");
        let failing = format!("cargo test pinned_{seed}");
        for turn in 0..200_usize {
            let request = conversation.prepare(&model)?;
            assert!(request.bytes() <= window, "seed {seed} turn {turn}");
            if turn > 5 {
                let seen = format!("{:?}", conversation.render());
                assert!(seen.contains(&path), "seed {seed} turn {turn}: the file");
                assert!(
                    seen.contains(&failing),
                    "seed {seed} turn {turn}: the failure"
                );
            }
            let (reply, answer) = match turn {
                3 => (
                    format!("{{\"edit\":{{\"path\":\"{path}\"}}}}"),
                    Answer::Observed {
                        step: turn,
                        command: format!("edit {path}"),
                        status: String::from("edited"),
                        output: Some(String::from("digest a -> b")),
                    },
                ),
                5 => cut_turn(&mut rng, turn, &failing, 101),
                _ => cut_turn(&mut rng, turn, &format!("cargo build -p step{turn}"), 0),
            };
            conversation.push(reply, answer);
        }
        let seen = format!("{:?}", conversation.render());
        assert!(
            conversation.tally.folded > 190,
            "seed {seed}: the early turns folded"
        );
        assert!(
            seen.contains("last passing check: step 199: cargo build -p step199"),
            "seed {seed}"
        );
    }
    Ok(())
}

/// A failing check that passes later leaves the open failures; a timeout and a signal are
/// failures and a person's interrupt is no check; the pinned block keeps at most its bounds,
/// the newest kept, and counts what it lets go.
#[test]
fn sim_compaction_pins_keep_their_bounds_and_close_a_passed_failure() -> TestResult {
    let mut rng = Seeded::from_seed(11);
    let mut conversation = Conversation::new(SYSTEM, String::from("Task"), 1 << 20);
    for turn in 0..100_usize {
        let edited = Answer::Observed {
            step: turn,
            command: format!("edit src/f{turn}.rs"),
            status: String::from("edited"),
            output: Some(String::from("digest a -> b")),
        };
        conversation.push(String::from("{}"), edited);
        let (reply, failed) = cut_turn(&mut rng, turn, &format!("check {turn}"), 1);
        conversation.push(reply, failed);
    }
    let (reply, passed) = cut_turn(&mut rng, 100, "check 99", 0);
    conversation.push(reply, passed);
    let pinned = conversation.pins.text().ok_or("facts are pinned")?;
    assert!(
        pinned.contains("src/f99.rs") && !pinned.contains("src/f67.rs,"),
        "{pinned}"
    );
    assert!(
        pinned.contains(&format!("{} more", 100 - MAX_PINNED_PATHS)),
        "{pinned}"
    );
    assert!(
        !pinned.contains("open failure: step 99:"),
        "a passed check is no longer open: {pinned}"
    );
    assert!(
        pinned.contains("check 98 ->") && !pinned.contains("check 90 ->"),
        "{pinned}"
    );
    let open = pinned.matches("open failure: ").count();
    assert_eq!(open, MAX_OPEN_FAILURES.saturating_sub(1), "{pinned}");
    for (step, status) in [
        (101, "timed out; its process group was killed"),
        (102, "ended by a signal"),
        (
            103,
            "interrupted by the person; its process group was killed",
        ),
    ] {
        let ended = Answer::Observed {
            step,
            command: format!("slow {step}"),
            status: status.to_owned(),
            output: None,
        };
        conversation.push(String::from("{}"), ended);
    }
    let ended = conversation.pins.text().ok_or("facts are pinned")?;
    assert!(
        ended.contains("open failure: step 101: slow 101"),
        "{ended}"
    );
    assert!(
        ended.contains("open failure: step 102: slow 102"),
        "{ended}"
    );
    assert!(!ended.contains("slow 103"), "{ended}");
    Ok(())
}

/// A window too small for the head and the pinned block is a typed refusal, never a
/// silent cut of the pinned facts.
#[test]
fn sim_compaction_a_window_below_the_pins_is_refused_by_type() -> TestResult {
    let mut rng = Seeded::from_seed(3);
    let model = client(4_096)?;
    let mut conversation = Conversation::new(SYSTEM, String::from("Task"), model.request_bound());
    for turn in 0..40_usize {
        let long = format!("edit src/{}{turn}.rs", "p".repeat(150));
        let edited = Answer::Observed {
            step: turn,
            command: long,
            status: String::from("edited"),
            output: Some(String::from("digest a -> b")),
        };
        conversation.push(String::from("{}"), edited);
        let (reply, answer) = cut_turn(&mut rng, turn, &format!("check {turn}"), 2);
        conversation.push(reply, answer);
    }
    let refused = conversation.prepare(&model);
    assert!(
        matches!(refused, Err(Overflow::Irreducible { window: 4_096, .. })),
        "{refused:?}"
    );
    Ok(())
}
