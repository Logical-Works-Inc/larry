//! Seeded simulations of the proof strength a receipt seals (larry#701, ADR 0179).
//!
//! Source: RFC 8032 (a holder of the key can sign any bytes, so a verifier must derive the
//! claim, not read it) and the estate PRs #285 to #291, whose receipts named no journey and no
//! before and after number.
//! Requirement proved: the strength is derived from the sealed evidence alone, and a sealed
//! strength the evidence does not show is refused.

use lgwks_std::json::{self, Value, json};
use lgwks_std::seeded::Seeded;
use lgwks_std::sign::{self, SecretKey};

use super::super::{ALGORITHM, RECEIPT, ReceiptError, TAG, seal, seeded_key, verify};
use crate::json_at::At;

/// What every test here returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds each simulation sweeps.
const SEEDS: u64 = 64;

/// A passing run with the proof evidence given.
fn body(journeys: &Value, numbers: &Value, claims: &Value) -> Value {
    json!({
        "task_id": "t",
        "task_digest": "d",
        "results": [{"exit_code": 0, "timed_out": false}],
        "denied": [],
        "diff": "",
        "diff_truncated": false,
        "proof": {"journeys": journeys, "numbers": numbers, "claims": claims},
    })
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
        let (accepted, strength) = sealed(body(&json!(journeys), &json!([]), &json!([])), &key)?;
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
        let (accepted, strength) = sealed(body(&json!([]), &numbers, &claims), &key)?;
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
        let journeys: Vec<Value> = (0..rng.below(4)?).map(|_| journey(0, false)).collect();
        let run = body(&json!(journeys), &json!([]), &json!(["speed"]));
        let (report, _) = seal(run, &key, 1);
        let public = key.public_key();
        assert!(verify(forged(report.clone(), &key)?.as_bytes(), &public).is_ok());
        for (member, lie) in [
            ("journeys_passed", json!(9)),
            ("numbers_measured", json!(1)),
            ("bare_claims", json!([])),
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

/// A report sealed with no proof derives none and verifies, and one that claims a strength
/// beside no evidence of its own is judged by what it holds.
#[test]
fn a_report_with_no_proof_has_no_strength() -> TestResult {
    let mut rng = Seeded::from_seed(0);
    let key = seeded_key(&mut rng);
    let mut plain = body(&json!([]), &json!([]), &json!([]));
    plain
        .as_object_mut()
        .ok_or("a body is an object")?
        .remove("proof");
    let (report, accepted) = seal(plain, &key, 1);
    let verdict = verify(report.to_string().as_bytes(), &key.public_key())?;
    assert_eq!(verdict.accepted(), accepted);
    assert_eq!(verdict.proof(), None);
    Ok(())
}
