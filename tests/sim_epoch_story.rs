//! The security epoch under hostile hands: the fence walks against a model, a rolled-back host
//! restores into a world it never saw, and a stored epoch never reads back as another number.
//!
//! Sources: E71 (an epoch only goes up, never wraps, and a replayed older snapshot is absorbed,
//! never obeyed), D48 (freshness is a fact about now), R87 (offline exposure is a count),
//! CWE-190 (integer wrap) and CWE-20 (hostile stored text). The oracle is plain integers and a
//! four-line model of the fence, never the fence's own broker. One seed draws every world and
//! every world is driven twice, so a seed that diverges from itself is a failing seed.

mod fence_kit;
#[path = "support/rng.rs"]
mod rng;
mod support;

use std::collections::BTreeSet;

use lgwks_larry::contracts::authority::SecurityEpoch;
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::ProjectionBackend;
use lgwks_larry::runtime::restore;
use lgwks_larry::runtime::{FenceError, FenceRefusal, RevocationFence};
use lgwks_std::json;

use fence_kit::{runtime_at, settings_at, work};
use rng::Rng;
use support::{Client, TestRuntime, clock, operation};

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The last epoch: no broker generation stands there, so a report of it closes the fence.
const TOP: u64 = u64::MAX;

/// A value below `bound`.
fn below(rng: &mut Rng, bound: u32) -> u64 {
    u64::from(rng.below(bound))
}

/// One of `items`.
fn pick<T: Copy>(rng: &mut Rng, items: &[T]) -> Outcome<T> {
    let bound = u32::try_from(items.len())?;
    items
        .get(rng.index(bound)?)
        .copied()
        .ok_or_else(|| "nothing to pick".into())
}

/// An epoch number: the edges of the number line, a neighbour of `near`, or a small one.
fn epoch_near(rng: &mut Rng, near: u64) -> u64 {
    match below(rng, 8) {
        0 => 0,
        1 => TOP,
        2 => TOP.saturating_sub(1),
        3 => TOP.saturating_sub(2),
        4 => near,
        5 => near.saturating_add(1),
        6 => near.saturating_sub(1),
        _ => below(rng, 6),
    }
}

/// One walk of a fool at the fence, each answer as text.
fn walk(seed: u64) -> Outcome<Vec<String>> {
    let mut rng = Rng(seed ^ 0x00E7_1F3A_C000);
    // A world that starts at the bottom, in the middle or a step from the top of the space.
    let start = match below(&mut rng, 3) {
        0 => 0,
        1 => below(&mut rng, 5),
        _ => TOP.saturating_sub(1).saturating_sub(below(&mut rng, 4)),
    };
    // Zero is the kill switch: a contact never lifts it.
    let bound = pick(&mut rng, &[0_u32, 1, 7, u32::MAX])?;
    let mut fence = RevocationFence::new(SecurityEpoch::new(start), bound)?;
    let (mut standing, mut closed) = (start, false);
    let mut named: BTreeSet<u8> = BTreeSet::new();
    let mut transcript = Vec::new();
    for step in 0..40_u32 {
        let before = fence.epoch()?;
        let said = match below(&mut rng, 5) {
            0 | 1 => {
                let report = epoch_near(&mut rng, standing);
                let got = fence.authenticate(SecurityEpoch::new(report));
                let want = if closed {
                    Err(FenceError::Closed)
                } else if report == TOP {
                    closed = true;
                    Err(FenceError::EpochExhausted)
                } else {
                    standing = standing.max(report);
                    Ok(SecurityEpoch::new(standing))
                };
                assert_eq!(got, want, "seed {seed} step {step}: report {report}");
                format!("report {report} -> {got:?}")
            }
            2 => {
                let got = fence.advance_epoch();
                let want = if closed {
                    Err(FenceError::Closed)
                } else if standing == TOP.saturating_sub(1) {
                    Err(FenceError::EpochExhausted)
                } else {
                    standing = standing.saturating_add(1);
                    Ok(SecurityEpoch::new(standing))
                };
                assert_eq!(got, want, "seed {seed} step {step}: advance");
                format!("advance -> {got:?}")
            }
            _ => {
                let number = u8::try_from(below(&mut rng, 6).saturating_add(1))?;
                let got = fence.revoke(operation(number));
                // A withdrawal is refused for nothing: not for lateness, not for repetition.
                assert_eq!(
                    got,
                    Ok(named.insert(number)),
                    "seed {seed} step {step}: withdraw {number}"
                );
                format!("revoke {number} -> {got:?}")
            }
        };
        let after = fence.epoch()?;
        assert!(
            after >= before,
            "seed {seed} step {step}: an epoch went back"
        );
        assert_eq!(after.value(), standing, "seed {seed} step {step}: standing");
        assert_eq!(
            fence.offline_bound()?,
            bound,
            "seed {seed} step {step}: no contact rewrites the ceiling"
        );
        assert_eq!(fence.offline_spent()?, 0, "seed {seed} step {step}: spent");
        for number in 1..=6_u8 {
            assert_eq!(
                fence.is_revoked(operation(number)),
                named.contains(&number),
                "seed {seed} step {step}: withdrawn set"
            );
        }
        transcript.push(said);
    }
    Ok(transcript)
}

/// A host partitioned from its authority source is lied to by every clock, every restore and every
/// replayed snapshot, in any order, at the bottom and at the very top of the number line. Whatever
/// the order, the fence stands at the highest epoch it was ever told, never lower; the last epoch
/// closes it for good; a withdrawal is never refused for being late or repeated; and no contact
/// lifts a zero bound.
#[test]
fn sim_a_fence_walked_by_a_fool_stands_where_the_model_says_and_never_goes_back() -> Outcome {
    for seed in 0..1_500_u64 {
        let first = walk(seed)?;
        let second = walk(seed)?;
        assert_eq!(first, second, "seed {seed}: one seed, one walk");
    }
    Ok(())
}

/// What a fence that has stood at `standing` says to an effect admitted at `admitted`, once the
/// offline allowance is not in the way.
fn judged(admitted: u64, standing: u64) -> Option<FenceRefusal> {
    match admitted.cmp(&standing) {
        std::cmp::Ordering::Less => Some(FenceRefusal::StaleEpoch {
            admitted: SecurityEpoch::new(admitted),
            current: SecurityEpoch::new(standing),
        }),
        std::cmp::Ordering::Greater => Some(FenceRefusal::NeverIssued {
            admitted: SecurityEpoch::new(admitted),
            current: SecurityEpoch::new(standing),
        }),
        std::cmp::Ordering::Equal => None,
    }
}

/// One host: an effect admitted at epoch `admitted` is open when the machine dies; it restarts on
/// settings that say `restored` (last month's config, a rolled-back container image, or a newer
/// one), tries to work before it has heard from the source, then hears `report`.
fn restore_journey(
    seed: u64,
    admitted: u64,
    restored: u64,
    report: u64,
    bound: u32,
) -> Outcome<Vec<String>> {
    let op = operation(1);
    let mut original = runtime_at(SecurityEpoch::new(admitted), bound, ScriptedOwner::new())?;
    original.submit(work(1, op, ReconciliationStrategy::IdempotentRetrySafe)?)?;
    let first = original.tick()?;
    assert_eq!(first.authorized(), &[op], "seed {seed}: admitted");
    assert_eq!(
        original.owner().dispatched(),
        &[op],
        "seed {seed}: sent once"
    );
    let mut back: TestRuntime = restore(
        settings_at(SecurityEpoch::new(restored), bound)?,
        ScriptedOwner::new(),
        clock()?,
        original.into_journal(),
    )?;
    let note = format!("seed {seed}: admitted {admitted} restored {restored} report {report}");
    assert_eq!(
        back.fence().epoch()?.value(),
        restored,
        "{note}: the fence stands where told"
    );
    assert_eq!(
        back.fence().offline_spent()?,
        bound,
        "{note}: a restart recharges nothing"
    );

    // Before the source is heard: the epoch is judged first, the allowance only after it.
    let wanted = match judged(admitted, restored) {
        Some(refusal) => refusal,
        None => FenceRefusal::OfflineExposureExhausted { bound },
    };
    let mut told = Vec::new();
    for round in 0..2_u8 {
        let tick = back.tick()?;
        assert_eq!(
            tick.fenced(),
            &[(op, wanted.clone())],
            "{note}: before contact, tick {round}"
        );
        assert!(
            back.owner().dispatched().is_empty(),
            "{note}: nothing reached its owner"
        );
        told.push(wanted.to_string());
    }
    assert_eq!(
        back.projection().receipts().len(),
        0,
        "{note}: a fenced reach resolves nothing"
    );

    // The contact: a report of the last epoch closes the fence; any other lifts the allowance and
    // moves the fence to the later of what it stood at and what it was told.
    let contact = back.fence_mut().authenticate(SecurityEpoch::new(report));
    let (standing, expected) = if report == TOP {
        assert_eq!(contact, Err(FenceError::EpochExhausted), "{note}");
        (restored, Some(FenceRefusal::Closed))
    } else {
        let standing = restored.max(report);
        assert_eq!(contact, Ok(SecurityEpoch::new(standing)), "{note}");
        (standing, judged(admitted, standing))
    };
    assert_eq!(
        back.fence().epoch()?.value(),
        standing,
        "{note}: standing after contact"
    );
    let after = back.tick()?;
    match expected {
        Some(refusal) => {
            assert_eq!(after.fenced(), &[(op, refusal)], "{note}: after contact");
            assert!(
                back.owner().dispatched().is_empty(),
                "{note}: still nothing reached"
            );
        }
        None => {
            assert!(
                after.fenced().is_empty(),
                "{note}: the generation that admitted it stands"
            );
            assert_eq!(
                back.owner().dispatched(),
                &[op],
                "{note}: the retry proceeds, once"
            );
            assert_eq!(
                back.fence().offline_spent()?,
                1,
                "{note}: and spends one reach"
            );
        }
    }
    told.push(format!("{standing}"));
    Ok(told)
}

/// An epoch a fence can hold, drawn from the edges and the small numbers.
fn holdable(rng: &mut Rng) -> Outcome<u64> {
    let edges = [0, 1, 2, 3, TOP.saturating_sub(2), TOP.saturating_sub(1)];
    Ok(if below(rng, 3) == 0 {
        pick(rng, &edges)?
    } else {
        below(rng, 5)
    })
}

/// Last month's backup of the host's config, a container restart that lost its epoch file and a
/// replayed device snapshot meet an effect admitted under another generation. Below the admission
/// epoch the fence never reached it (an investigation of the restore, not of revocation); above it
/// the authority moved on (stale); equal, the host still may not reach out until the source has
/// been heard. A contact moves the fence to the later epoch and never back, and a report of the
/// last epoch closes it. At no step does the owner see a reach it should not.
#[test]
fn sim_a_host_restored_into_another_generation_is_fenced_by_the_documented_rule() -> Outcome {
    for seed in 0..400_u64 {
        let mut rng = Rng(seed ^ 0x2E57_002E);
        let admitted = holdable(&mut rng)?;
        let restored = holdable(&mut rng)?;
        let report = if below(&mut rng, 3) == 0 {
            pick(&mut rng, &[TOP, TOP.saturating_sub(1), 0, 1, 2])?
        } else {
            below(&mut rng, 5)
        };
        let bound = pick(&mut rng, &[1_u32, 2, 64])?;
        let first = restore_journey(seed, admitted, restored, report, bound)?;
        let second = restore_journey(seed, admitted, restored, report, bound)?;
        assert_eq!(first, second, "seed {seed}: one seed, one journey");
    }
    Ok(())
}

/// An agent reads its own log and replays the line it finds there; a backup restores a journal
/// whose epoch field a hand has edited. A stored epoch is exactly the number it names or it is
/// refused: past the top it neither wraps to the bottom (which would un-withdraw a generation)
/// nor saturates onto the last epoch (which would close the fence for good); a negative number, a
/// fraction, a word, a letter dressed as a digit and a zero-width space are no epoch at all.
#[test]
fn sim_a_stored_epoch_reads_back_as_exactly_its_number_or_is_refused() -> Outcome {
    let refused: &[&str] = &[
        "18446744073709551616",
        "18446744073709551617",
        "36893488147419103232",
        "340282366920938463463374607431768211455",
        "99999999999999999999999999999999999999999",
        "-1",
        "-18446744073709551615",
        "1.5",
        "0.5",
        "18446744073709551615.5",
        "\"\"",
        "null",
        "true",
        "[]",
        "[7]",
        "{}",
        "{\"epoch\":7}",
        "NaN",
        "Infinity",
        "-Infinity",
        "0x10",
        "7a",
        "7 7",
        "7\u{200b}",
        "\u{200b}7",
        "\u{0667}",
        "epoch 7",
        "",
    ];
    for text in refused {
        let decoded = json::from_str::<SecurityEpoch>(text);
        assert!(
            decoded.is_err(),
            "{text:?} named no epoch but decoded to {decoded:?}"
        );
    }
    // Lenient readers may refuse these; none may read them as another number.
    let spellings: &[(&str, u64)] = &[
        ("007", 7),
        ("+7", 7),
        ("7.0", 7),
        ("7e0", 7),
        ("1e3", 1_000),
        ("1E3", 1_000),
        ("\"7\"", 7),
        (" 7", 7),
        ("7 ", 7),
        ("7\n", 7),
        ("\t7\r\n", 7),
        ("-0", 0),
        ("18446744073709551615.0", TOP),
        ("1.8446744073709551615e19", TOP),
    ];
    for &(text, number) in spellings {
        if let Ok(read) = json::from_str::<SecurityEpoch>(text) {
            assert_eq!(read.value(), number, "{text:?} read as another number");
        }
    }
    // Every number reads back as itself, and any decimal past the top is refused, never wrapped.
    for seed in 0..1_500_u64 {
        let mut rng = Rng(seed ^ 0x00DE_C0DE);
        let near = rng.next();
        let number = epoch_near(&mut rng, near);
        let text = json::to_string(&SecurityEpoch::new(number))?;
        assert_eq!(
            text,
            number.to_string(),
            "seed {seed}: an epoch is a bare number"
        );
        let again: SecurityEpoch = json::from_str(&text)?;
        assert_eq!(again.value(), number, "seed {seed}: read back");
        let shift = u32::try_from(below(&mut rng, 60))?;
        let beyond = u128::from(TOP)
            .saturating_add(1)
            .saturating_add(u128::from(rng.next().wrapping_shr(shift)));
        let decoded = json::from_str::<SecurityEpoch>(&beyond.to_string());
        assert!(
            decoded.is_err(),
            "seed {seed}: {beyond} decoded to {decoded:?}"
        );
    }
    Ok(())
}
