//! Seeded simulations of the proof strength a receipt seals (larry#701, larry#710, ADR 0179)
//! and of the floor a run is held to (larry#711, ADR 0210).
//!
//! Source: cargo-mutants' four summaries, git's unified diff format, RFC 8032 (a holder of the
//! key can sign any bytes, so a verifier must derive the claim, not read it) and PR #291's
//! sizes: 559 lines added, 235 removed, one mutant, no journey.
//! Requirement proved: the strength is derived from the sealed evidence alone, only viable
//! mutants on added lines count, a run under its floor is never accepted, and a sealed
//! strength or verdict the evidence does not show is refused.

use std::fmt::Write as _;

use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;
use lgwks_std::sign::{self, SecretKey};

use super::super::{ALGORITHM, RECEIPT, ReceiptError, TAG, seal, seeded_key, verify};
use crate::executor::{Floor, FloorError};
use crate::json_at::At;

/// What every test here returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A diff and the file and new-side number of each line it adds.
type Change = (String, Vec<(String, u64)>);

/// Seeds each simulation sweeps.
const SEEDS: u64 = 64;

/// A diff over a few files that adds `added` lines and removes `removed`, whose lines look
/// like headers (`+++`, `---`) so only a reader that knows it is inside a hunk counts them.
fn change(
    rng: &mut Seeded,
    added: u64,
    removed: u64,
) -> Result<Change, Box<dyn std::error::Error>> {
    let mut diff = String::new();
    let mut lines = Vec::new();
    let (mut added, mut removed, mut file) = (added, removed, 0_u64);
    while added > 0 || removed > 0 {
        let name = format!("src/part {file}.rs");
        let adds = added.min(rng.below(400)?.saturating_add(1));
        let drops = removed.min(rng.below(400)?.saturating_add(1));
        let start = rng.below(900)?.saturating_add(1);
        write!(
            diff,
            "diff --git a/{name} b/{name}\nindex 1..2 100644\n--- a/{name}\n+++ b/{name}\t\n\
             @@ -{start},{old} +{start},{new} @@ fn f()\n same\n",
            old = drops.saturating_add(1),
            new = adds.saturating_add(1),
        )?;
        for _ in 0..drops {
            diff.push_str("--- an old comment\n");
        }
        for offset in 0..adds {
            diff.push_str("+++counter;\n");
            lines.push((name.clone(), start.saturating_add(1).saturating_add(offset)));
        }
        added = added.saturating_sub(adds);
        removed = removed.saturating_sub(drops);
        file = file.saturating_add(1);
    }
    Ok((diff, lines))
}

/// One sealed mutant.
fn mutant(file: &str, line: u64, serial: u64, outcome: &str) -> Value {
    json!({"file": file, "line": line, "name": format!("mutant {serial}"), "outcome": outcome})
}

/// `count` caught mutants on the change's first added lines.
fn caught(lines: &[(String, u64)], count: usize) -> Vec<Value> {
    lines
        .iter()
        .take(count)
        .map(|&(ref file, line)| mutant(file, line, 0, "CaughtMutant"))
        .collect()
}

/// A passing run of the change `diff` with the proof evidence given.
fn body(diff: &str, mutants: &[Value], journeys: &Value, claims: &Value, numbers: &Value) -> Value {
    json!({
        "task_id": "t",
        "task_digest": "d",
        "results": [{"exit_code": 0, "timed_out": false}],
        "denied": [],
        "diff": diff,
        "diff_truncated": false,
        "proof": {
            "mutants": {"outcomes": mutants},
            "journeys": journeys,
            "numbers": numbers,
            "claims": claims,
        },
    })
}

/// [`body`] with mutants alone.
fn plain(diff: &str, mutants: &[Value]) -> Value {
    body(diff, mutants, &json!([]), &json!([]), &json!([]))
}

/// The floor row `mutants` per 100 changed lines, `killed` percent and `journeys`.
fn floor(mutants: u64, killed: u64, journeys: u64) -> Value {
    json!({"mutants_per_100_lines": mutants, "killed_percent": killed, "journeys": journeys})
}

/// `run` held to the floor row `row`.
fn under(mut run: Value, row: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    run.get_mut("proof")
        .and_then(Value::as_object_mut)
        .ok_or("a body with a proof")?
        .insert("floor".to_owned(), row.clone());
    Ok(run)
}

/// Seals `body`, verifies it under the same key and returns the verdict with the strength
/// the seal wrote.
fn sealed(body: Value, key: &SecretKey) -> Result<(bool, Value), Box<dyn std::error::Error>> {
    let (report, accepted) = seal(body, key, 1);
    let strength = report.at("/proof/strength")?.clone();
    let verdict = verify(report.to_string().as_bytes(), &key.public_key())?;
    assert_eq!(verdict.accepted(), accepted, "{report}");
    assert_eq!(verdict.proof(), Some(&strength), "{report}");
    Ok((accepted, strength))
}

/// Signs `report`'s members as they stand, as a holder of the key can.
fn forged(mut report: Value, key: &SecretKey) -> Result<String, Box<dyn std::error::Error>> {
    report
        .as_object_mut()
        .ok_or("a report is an object")?
        .remove(RECEIPT);
    let signature = sign::sign(key, TAG, report.to_string().as_bytes());
    let receipt = json::json!({
        "alg": ALGORITHM,
        "key": lgwks_std::hex::encode(key.public_key().to_bytes()),
        "kid": 1,
        "signature": lgwks_std::hex::encode(signature.to_bytes()),
    });
    report
        .as_object_mut()
        .ok_or("a report is an object")?
        .insert(RECEIPT.to_owned(), receipt);
    Ok(report.to_string())
}

/// One journey result: it passed when it exited 0 inside its time.
fn journey(exit_code: i64, timed_out: bool) -> Value {
    json!({"exit_code": exit_code, "timed_out": timed_out})
}

/// Repeats, unviable and timed-out mutants, and mutants outside the added lines raise no
/// strength.
#[test]
fn sim_only_viable_mutants_on_added_lines_count_once() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let key = seeded_key(&mut rng);
        let removed = rng.below(30)?;
        let (diff, lines) = change(&mut rng, 40, removed)?;
        let count = usize::try_from(rng.below(20)?.saturating_add(1))?;
        let mut mutants = caught(&lines, count);
        let &(ref file, line) = lines.first().ok_or("an added line")?;
        mutants.push(mutant(file, line, 0, "CaughtMutant"));
        mutants.push(mutant(file, line, 1, "Unviable"));
        mutants.push(mutant(file, line, 2, "Timeout"));
        mutants.push(mutant(file, 100_000, 3, "CaughtMutant"));
        mutants.push(mutant("src/other.rs", line, 4, "CaughtMutant"));
        let (accepted, strength) = sealed(plain(&diff, &mutants), &key)?;
        assert!(accepted, "the strength alone refuses nothing: seed {seed}");
        assert_eq!(
            strength.get("changed_lines"),
            Some(&json!(removed.saturating_add(40))),
            "seed {seed}: {strength}"
        );
        assert_eq!(
            strength.get("mutants_sampled"),
            Some(&json!(count)),
            "seed {seed}: {strength}"
        );
        assert_eq!(strength.get("mutants_killed"), Some(&json!(count)));
    }
    Ok(())
}

/// An entry that is not whole drops only itself, wherever it sits, and a mutant listed both
/// caught and missed was not killed, in either order.
#[test]
fn sim_a_broken_entry_drops_only_itself_and_a_split_verdict_is_no_kill() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let key = seeded_key(&mut rng);
        let (diff, lines) = change(&mut rng, 40, 0)?;
        let count = usize::try_from(rng.below(20)?.saturating_add(1))?;
        let mut mutants = caught(&lines, count);
        let &(ref file, line) = lines.last().ok_or("an added line")?;
        for broken in [
            json!({"file": file}),
            json!({"file": file, "line": line, "name": "n", "outcome": "Success"}),
        ] {
            let at = rng.below(u64::try_from(mutants.len())?)?;
            mutants.insert(usize::try_from(at)?, broken);
        }
        mutants.insert(0, json!(null));
        for (serial, first, second) in [
            (1, "CaughtMutant", "MissedMutant"),
            (2, "MissedMutant", "CaughtMutant"),
        ] {
            mutants.push(mutant(file, line, serial, first));
            mutants.push(mutant(file, line, serial, second));
        }
        let (_, strength) = sealed(plain(&diff, &mutants), &key)?;
        assert_eq!(
            strength.get("mutants_sampled"),
            Some(&json!(count.saturating_add(2))),
            "seed {seed}: {strength}"
        );
        assert_eq!(
            strength.get("mutants_killed"),
            Some(&json!(count)),
            "seed {seed}: {strength}"
        );
    }
    Ok(())
}

/// PR #291's receipts, replayed: 794 changed lines and one mutant. A diff that was cut counts
/// no line and so no mutant.
#[test]
fn a_replay_of_pr_receipts_prints_its_proof_strength() -> TestResult {
    let mut rng = Seeded::from_seed(0);
    let key = seeded_key(&mut rng);
    let (diff, lines) = change(&mut rng, 559, 235)?;
    let run = plain(&diff, &caught(&lines, 1));
    let (_, strength) = sealed(run.clone(), &key)?;
    assert_eq!(
        strength,
        json!({
            "changed_lines": 794,
            "mutants_sampled": 1,
            "mutants_killed": 1,
            "milli_mutants_per_100_lines": 125,
            "journeys_passed": 0,
            "numbers_measured": 0,
            "bare_claims": [],
            "short": [],
        })
    );
    let (accepted, strength) = sealed(under(run.clone(), &floor(5, 60, 1))?, &key)?;
    assert!(!accepted, "the same run under a floor");
    assert_eq!(
        strength.get("short"),
        Some(&json!([
            "mutants: 1 sampled over 794 changed lines; the repo floor of 5 per 100 changed lines needs 40",
            "journeys: 0 passed; the repo floor needs 1",
        ]))
    );
    let mut cut = run;
    cut.as_object_mut()
        .ok_or("a body is an object")?
        .insert("diff_truncated".to_owned(), json!(true));
    let (_, strength) = sealed(cut, &key)?;
    assert_eq!(strength.get("changed_lines"), Some(&Value::Null));
    assert_eq!(strength.get("mutants_sampled"), Some(&json!(0)));
    assert_eq!(
        strength.get("milli_mutants_per_100_lines"),
        Some(&Value::Null)
    );
    Ok(())
}

/// Of seeded passing, failing and timed-out journeys, exactly the passing ones are counted,
/// and a failed journey is recorded without changing the verdict.
#[test]
fn sim_only_passing_journeys_are_counted() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let key = seeded_key(&mut rng);
        let passing = rng.below(6)?;
        let journeys: Vec<Value> = (0..passing)
            .map(|_| journey(0, false))
            .chain([journey(1, false), journey(0, true), json!(null)])
            .collect();
        let run = body("", &[], &json!(journeys), &json!([]), &json!([]));
        let (accepted, strength) = sealed(run, &key)?;
        assert!(accepted, "seed {seed}");
        assert_eq!(
            strength.get("journeys_passed"),
            Some(&json!(passing)),
            "seed {seed}: {strength}"
        );
    }
    Ok(())
}

/// A speed or cost claim with no number measured on both sides is a bare claim.
#[test]
fn sim_a_claim_with_no_before_and_after_receipt_is_bare() -> TestResult {
    let mut rng = Seeded::from_seed(0);
    let key = seeded_key(&mut rng);
    let claims = json!(["speed", "cost"]);
    let speed = json!({"claim": "speed", "before": "12", "after": "9"});
    for (cost, measured, bare) in [
        (
            json!({"claim": "cost", "before": "1", "after": null}),
            1,
            json!(["cost"]),
        ),
        (
            json!({"claim": "cost", "before": null, "after": "1"}),
            1,
            json!(["cost"]),
        ),
        (
            json!({"claim": "cost", "before": "1", "after": "1"}),
            2,
            json!([]),
        ),
    ] {
        let numbers = json!([speed, cost]);
        let run = body("", &[], &json!([]), &claims, &numbers);
        let (accepted, strength) = sealed(run, &key)?;
        assert!(accepted, "a bare claim is recorded, not refused");
        assert_eq!(strength.get("numbers_measured"), Some(&json!(measured)));
        assert_eq!(strength.get("bare_claims"), Some(&bare), "{strength}");
    }
    Ok(())
}

/// A strength the evidence does not show is refused even under a good signature.
#[test]
fn sim_a_forged_proof_strength_is_inconsistent() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let key = seeded_key(&mut rng);
        let (diff, lines) = change(&mut rng, 200, 0)?;
        let journeys: Vec<Value> = (0..rng.below(4)?).map(|_| journey(0, false)).collect();
        let run = body(
            &diff,
            &caught(&lines, 2),
            &json!(journeys),
            &json!(["speed"]),
            &json!([]),
        );
        let (report, _) = seal(run, &key, 1);
        let public = key.public_key();
        assert!(verify(forged(report.clone(), &key)?.as_bytes(), &public).is_ok());
        for (member, lie) in [
            ("changed_lines", json!(40)),
            ("mutants_sampled", json!(10)),
            ("mutants_killed", json!(10)),
            ("milli_mutants_per_100_lines", json!(5_000)),
            ("journeys_passed", json!(9)),
            ("numbers_measured", json!(1)),
            ("bare_claims", json!([])),
            (
                "short",
                json!(["journeys: 0 passed; the repo floor needs 1"]),
            ),
        ] {
            let mut lied = report.clone();
            lied.get_mut("proof")
                .and_then(|proof| proof.get_mut("strength"))
                .and_then(Value::as_object_mut)
                .ok_or("a sealed strength")?
                .insert(member.to_owned(), lie);
            assert!(
                matches!(
                    verify(forged(lied, &key)?.as_bytes(), &public),
                    Err(ReceiptError::Inconsistent)
                ),
                "seed {seed}: forged {member}"
            );
        }
        let mut stripped = report;
        stripped
            .get_mut("proof")
            .and_then(Value::as_object_mut)
            .ok_or("a sealed proof")?
            .remove("strength");
        assert!(matches!(
            verify(forged(stripped, &key)?.as_bytes(), &public),
            Err(ReceiptError::Inconsistent)
        ));
    }
    Ok(())
}

/// A thousand changed lines under a floor of 5 per 100 are refused naming the floor at 2 and
/// at 49 sampled mutants, and accepted at 50, for every split of added and removed lines.
#[test]
fn sim_a_thousand_changed_lines_need_the_floors_share_of_mutants() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let key = seeded_key(&mut rng);
        let removed = rng.below(500)?;
        let (diff, lines) = change(&mut rng, 1_000_u64.saturating_sub(removed), removed)?;
        for (count, enough) in [(2_usize, false), (49, false), (50, true), (51, true)] {
            let run = under(plain(&diff, &caught(&lines, count)), &floor(5, 60, 0))?;
            let (accepted, strength) = sealed(run, &key)?;
            assert_eq!(accepted, enough, "seed {seed}: {strength}");
            assert_eq!(strength.get("changed_lines"), Some(&json!(1_000)));
            assert_eq!(strength.get("mutants_sampled"), Some(&json!(count)));
            let short = if enough {
                json!([])
            } else {
                json!([format!(
                    "mutants: {count} sampled over 1000 changed lines; the repo floor of 5 per 100 changed lines needs 50"
                )])
            };
            assert_eq!(strength.get("short"), Some(&short), "seed {seed}");
        }
    }
    Ok(())
}

/// A run meets its killed share exactly at the percent and never below it.
#[test]
fn sim_the_killed_floor_is_exact_at_its_percent() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let key = seeded_key(&mut rng);
        let (diff, lines) = change(&mut rng, 20, 0)?;
        let total = rng.below(20)?.saturating_add(1);
        let killed = rng.below(total.saturating_add(1))?;
        let percent = rng.below(101)?;
        let mutants: Vec<Value> = (0..total)
            .zip(&lines)
            .map(|(serial, &(ref file, line))| {
                let outcome = if serial < killed {
                    "CaughtMutant"
                } else {
                    "MissedMutant"
                };
                mutant(file, line, serial, outcome)
            })
            .collect();
        let run = under(plain(&diff, &mutants), &floor(0, percent, 0))?;
        let (accepted, strength) = sealed(run, &key)?;
        assert_eq!(
            accepted,
            killed.saturating_mul(100) >= percent.saturating_mul(total),
            "seed {seed}: {killed} of {total} at {percent}%: {strength}"
        );
    }
    Ok(())
}

/// Each share is met at equality and missed one under it: the killed percent, the mutants a
/// part of a hundred lines rounds up to and the journeys. A floor takes its own bounds and
/// nothing past them.
#[test]
fn sim_a_floor_holds_at_equality_and_takes_its_own_bounds() -> TestResult {
    let mut rng = Seeded::from_seed(0);
    let key = seeded_key(&mut rng);
    let (diff, lines) = change(&mut rng, 21, 0)?;
    for (killed, total, percent, enough) in [
        (3_usize, 5_usize, 60, true),
        (2, 5, 60, false),
        (1, 1, 100, true),
        (0, 0, 100, true),
        (0, 4, 0, true),
    ] {
        let mutants: Vec<Value> = lines
            .iter()
            .take(total)
            .enumerate()
            .map(|(serial, &(ref file, line))| {
                let outcome = if serial < killed {
                    "CaughtMutant"
                } else {
                    "MissedMutant"
                };
                mutant(file, line, 0, outcome)
            })
            .collect();
        let run = under(plain(&diff, &mutants), &floor(0, percent, 0))?;
        let (accepted, strength) = sealed(run, &key)?;
        assert_eq!(
            accepted, enough,
            "{killed} of {total} at {percent}%: {strength}"
        );
    }
    for (count, enough) in [(1_usize, false), (2, true)] {
        let run = under(plain(&diff, &caught(&lines, count)), &floor(5, 0, 0))?;
        let (accepted, strength) = sealed(run, &key)?;
        assert_eq!(accepted, enough, "{count} over 21 lines: {strength}");
    }
    for (passed, enough) in [(1_usize, false), (2, true), (3, true)] {
        let journeys: Vec<Value> = (0..passed).map(|_| journey(0, false)).collect();
        let run = body("", &[], &json!(journeys), &json!([]), &json!([]));
        let (accepted, strength) = sealed(under(run, &floor(0, 0, 2))?, &key)?;
        assert_eq!(accepted, enough, "{passed} of 2 journeys: {strength}");
    }
    assert!(Floor::new(1_000, 100, 16).is_ok());
    assert_eq!(Floor::new(1_001, 100, 16), Err(FloorError::Mutants));
    assert_eq!(Floor::new(1_000, 101, 16), Err(FloorError::Killed));
    assert_eq!(Floor::new(1_000, 100, 17), Err(FloorError::Journeys));
    Ok(())
}

/// A floor that cannot be read, or a diff too long to count, is never a met floor; a floor
/// that asks for no mutants needs no line count.
#[test]
fn sim_a_floor_that_cannot_be_judged_is_never_met() -> TestResult {
    let mut rng = Seeded::from_seed(0);
    let key = seeded_key(&mut rng);
    let (diff, lines) = change(&mut rng, 10, 0)?;
    for row in [
        json!("five"),
        json!({}),
        json!({"mutants_per_100_lines": -1, "killed_percent": 0, "journeys": 0}),
        json!({"mutants_per_100_lines": 5, "killed_percent": 60}),
        floor(1_001, 0, 0),
    ] {
        let run = under(plain(&diff, &caught(&lines, 10)), &row)?;
        let (accepted, strength) = sealed(run, &key)?;
        assert!(!accepted, "{row}");
        assert!(
            strength.to_string().contains("floor is not readable"),
            "{row}: {strength}"
        );
    }
    for (row, enough) in [(floor(1, 0, 0), false), (floor(0, 0, 0), true)] {
        let mut cut = under(plain(&diff, &caught(&lines, 10)), &row)?;
        cut.as_object_mut()
            .ok_or("a body is an object")?
            .insert("diff_truncated".to_owned(), json!(true));
        let (_, strength) = sealed(cut, &key)?;
        assert_eq!(strength.get("changed_lines"), Some(&Value::Null));
        assert_eq!(
            strength.to_string().contains("the diff is not whole"),
            !enough,
            "{row}: {strength}"
        );
    }
    Ok(())
}

/// A run under its floor cannot be signed into an accepted one.
#[test]
fn sim_a_forged_verdict_over_a_floor_is_inconsistent() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let key = seeded_key(&mut rng);
        let (diff, lines) = change(&mut rng, 200, 0)?;
        let run = under(plain(&diff, &caught(&lines, 2)), &floor(5, 60, 0))?;
        let (report, accepted) = seal(run, &key, 1);
        assert!(!accepted, "seed {seed}: 2 of the 10 needed");
        let public = key.public_key();
        assert!(verify(forged(report.clone(), &key)?.as_bytes(), &public).is_ok());
        let mut cleared = report.clone();
        cleared
            .get_mut("proof")
            .and_then(|proof| proof.get_mut("strength"))
            .and_then(Value::as_object_mut)
            .ok_or("a sealed strength")?
            .insert("short".to_owned(), json!([]));
        let mut claimed = report;
        claimed
            .as_object_mut()
            .ok_or("a report is an object")?
            .insert("accepted".to_owned(), json!(true));
        for lie in [cleared, claimed] {
            assert!(
                matches!(
                    verify(forged(lie, &key)?.as_bytes(), &public),
                    Err(ReceiptError::Inconsistent)
                ),
                "seed {seed}"
            );
        }
    }
    Ok(())
}

/// A report sealed with no proof derives none and verifies, and one that claims a strength
/// beside no evidence of its own is judged by what it holds.
#[test]
fn a_report_with_no_proof_has_no_strength() -> TestResult {
    let mut rng = Seeded::from_seed(0);
    let key = seeded_key(&mut rng);
    let mut bare = plain("", &[]);
    bare.as_object_mut()
        .ok_or("a body is an object")?
        .remove("proof");
    let (report, accepted) = seal(bare, &key, 1);
    let verdict = verify(report.to_string().as_bytes(), &key.public_key())?;
    assert_eq!(verdict.accepted(), accepted);
    assert_eq!(verdict.proof(), None);
    Ok(())
}
