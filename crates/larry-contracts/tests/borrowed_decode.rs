//! The replay and reach hot paths copy nothing they only read (larry#482): an id or a digest
//! decodes from text the format lends, and `decide` gives one answer per pair of scope sets
//! from grant sets built once. The percentiles are printed, never asserted.

#![cfg(feature = "serde")]

#[path = "../../../tests/support/admitted.rs"]
mod admitted;

use std::collections::BTreeSet;
use std::io::Write;
use std::time::{Duration, Instant, SystemTime};

use admitted::admitted;
use larry_contracts::authority::{BudgetUnit, Scope};
use larry_contracts::ids::{
    CommandId, ContentDigest, EffectId, OperationId, RunId, TenantId, WorkerId, WorkspaceId,
};
use larry_contracts::replay::{
    BudgetSnapshot, CapabilitySnapshot, Decision, DenialReason, EffectRequest, PinnedInputs,
    PolicySnapshot, ReplayRecord, ValiditySnapshot, decide,
};
use lgwks_std::json;
use lgwks_std::json::serde::de::{self, Deserialize, Deserializer, Visitor};

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// How many sets six scopes can form.
const SETS: usize = 64;

/// A format that holds its text and hands it out only borrowed. Asking it for anything
/// owned is the copy a decode must not make, so it refuses.
struct BorrowedOnly<'de>(&'de str);

impl<'de> Deserializer<'de> for BorrowedOnly<'de> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(de::Error::custom("an owned value was asked for"))
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_borrowed_str(self.0)
    }

    lgwks_std::json::serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

/// `text` decoded as a `T` from borrowed text alone.
fn lent<'de, T: Deserialize<'de>>(text: &'de str) -> Result<T, de::value::Error> {
    T::deserialize(BorrowedOnly(text))
}

#[test]
fn every_id_and_digest_decodes_from_borrowed_text() -> Outcome {
    let text = "01234567-89ab-cdef-fedc-ba9876543210";
    assert_eq!(lent::<TenantId>(text)?, text.parse::<TenantId>()?);
    assert_eq!(lent::<RunId>(text)?, text.parse::<RunId>()?);
    assert_eq!(lent::<WorkspaceId>(text)?, text.parse::<WorkspaceId>()?);
    assert_eq!(lent::<WorkerId>(text)?, text.parse::<WorkerId>()?);
    assert_eq!(lent::<CommandId>(text)?, text.parse::<CommandId>()?);
    assert_eq!(lent::<EffectId>(text)?, text.parse::<EffectId>()?);
    assert_eq!(lent::<OperationId>(text)?, text.parse::<OperationId>()?);

    let framed = ContentDigest::over(&[b"framed"]);
    let framed_text = framed.to_string();
    assert_eq!(lent::<ContentDigest>(&framed_text)?, framed);
    // A bare-hex digest is one from before the frame, and stays that.
    let bare_text = framed.to_hex();
    let bare = lent::<ContentDigest>(&bare_text)?;
    assert_eq!(bare.to_string(), bare_text);
    assert_ne!(bare, framed);

    // The borrowed path refuses what the owned one refused.
    let nil = "00000000-0000-0000-0000-000000000000";
    assert!(lent::<TenantId>(nil).is_err());
    assert!(lent::<RunId>("not-a-uuid").is_err());
    assert!(lent::<ContentDigest>("v2:short").is_err());
    let number = json::from_str::<TenantId>("5")
        .err()
        .map(|error| error.to_string());
    assert!(
        number
            .as_deref()
            .is_some_and(|told| told.contains("expected a string")),
        "{number:?}"
    );
    Ok(())
}

/// The scope at `bit` of a set mask, in the order `decide` names the first refused one.
const fn scope_at(bit: usize) -> Scope {
    match bit {
        0 => Scope::FileRead,
        1 => Scope::FileWrite,
        2 => Scope::NetworkEgress,
        3 => Scope::ProcessSpawn,
        4 => Scope::ModelInvoke,
        _ => Scope::ModelCommand,
    }
}

/// The scopes whose bit is set in `mask`.
fn scope_set(mask: usize) -> BTreeSet<Scope> {
    (0..6)
        .filter(|bit| (mask >> bit) & 1 == 1)
        .map(scope_at)
        .collect()
}

/// A fixed instant, `seconds` after the epoch.
fn at(seconds: u64) -> Outcome<SystemTime> {
    Ok(SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))
        .ok_or("instant overflow")?)
}

/// What `decide` is asked with: the three scope sets, with budget and lease to spare.
fn pinned(
    required: BTreeSet<Scope>,
    policy: BTreeSet<Scope>,
    capabilities: BTreeSet<Scope>,
) -> Outcome<PinnedInputs> {
    Ok(PinnedInputs::new(
        EffectRequest::new(
            admitted(OperationId::from_bytes, [7; 16]),
            required,
            1,
            BudgetUnit::Requests,
            at(1_000)?,
        )?,
        PolicySnapshot::new(1, policy),
        BudgetSnapshot::new(10, BudgetUnit::Requests),
        CapabilitySnapshot::new(capabilities),
        ValiditySnapshot::new(at(2_000)?),
    ))
}

/// Judges every set an effect can require against every set that can be granted, once as
/// the policy and once as the worker's capabilities.
fn sweep() -> Result<(), String> {
    for required in 1..SETS {
        for granted in 0..SETS {
            let wanted = scope_set(required);
            let held = scope_set(granted);
            let missing = wanted.difference(&held).next().copied();
            for as_policy in [true, false] {
                let all = scope_set(SETS - 1);
                let (policy, capabilities) = if as_policy {
                    (held.clone(), all)
                } else {
                    (all, held.clone())
                };
                let told = pinned(wanted.clone(), policy, capabilities)
                    .map_err(|error| error.to_string())?
                    .decide();
                let expected = match missing {
                    None => Decision::Authorized,
                    Some(scope) if as_policy => Decision::Denied {
                        reason: DenialReason::PolicyRefuses { scope },
                    },
                    Some(scope) => Decision::Denied {
                        reason: DenialReason::CapabilityMissing { scope },
                    },
                };
                if told != expected {
                    return Err(format!(
                        "required {required} granted {granted}: {told:?}, not {expected:?}"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Two threads sweep at once, so a grant set is built under contention; every answer
/// names the first required scope the granted set lacks.
#[test]
fn decide_covers_every_pair_of_scope_sets_as_the_reference_says() -> Outcome {
    std::thread::scope(|threads| {
        let other = threads.spawn(sweep);
        let here = sweep();
        let there = match other.join() {
            Ok(swept) => swept,
            Err(_) => Err(String::from("the second sweep did not finish")),
        };
        here.and(there)
    })?;
    Ok(())
}

/// The sample at `rank` percent of sorted `samples`, in nanoseconds per operation.
fn percentile(samples: &[Duration], rank: usize, batch: u32) -> Outcome<u128> {
    let position = samples
        .len()
        .checked_mul(rank)
        .ok_or("percentile overflow")?
        .div_ceil(100)
        .saturating_sub(1);
    Ok(samples
        .get(position)
        .ok_or("no samples")?
        .as_nanos()
        .checked_div(u128::from(batch))
        .ok_or("empty batch")?)
}

/// Times 200 batches of `operation` and prints the per-operation percentiles.
fn measure(metric: &str, mut operation: impl FnMut() -> Outcome) -> Outcome {
    const BATCH: u32 = 1_000;
    let mut samples = Vec::with_capacity(200);
    for _ in 0..200 {
        let started = Instant::now();
        for _ in 0..BATCH {
            operation()?;
        }
        samples.push(started.elapsed());
    }
    samples.sort();
    let line = format!(
        "hot-path-bench metric={metric} samples=200 batch={BATCH} p50_ns={} p95_ns={} p99_ns={}\n",
        percentile(&samples, 50, BATCH)?,
        percentile(&samples, 95, BATCH)?,
        percentile(&samples, 99, BATCH)?,
    );
    std::io::stderr().lock().write_all(line.as_bytes())?;
    Ok(())
}

#[test]
fn decide_and_replay_decode_costs_are_printed() -> Outcome {
    let all = SETS - 1;
    let inputs = pinned(scope_set(all), scope_set(all), scope_set(all))?;
    measure("decide-six-scopes", || {
        assert_eq!(std::hint::black_box(&inputs).decide(), Decision::Authorized);
        Ok(())
    })?;
    // One reach of a read, the common shape: one scope required.
    let one = pinned(scope_set(1), scope_set(7), scope_set(7))?;
    measure("decide-one-scope", || {
        let decision = decide(
            std::hint::black_box(&one.request),
            &one.policy,
            &one.budget,
            &one.capabilities,
            &one.validity,
        );
        assert_eq!(decision, Decision::Authorized);
        Ok(())
    })?;
    let text = json::to_vec(&ReplayRecord::new(inputs, Decision::Authorized))?;
    measure("replay-record-decode", || {
        std::hint::black_box(json::from_slice::<ReplayRecord>(std::hint::black_box(
            &text,
        ))?);
        Ok(())
    })?;
    let ids = json::to_vec(&[admitted(TenantId::from_bytes, [9; 16]); 8])?;
    measure("eight-id-decode", || {
        std::hint::black_box(json::from_slice::<[TenantId; 8]>(std::hint::black_box(
            &ids,
        ))?);
        Ok(())
    })?;
    Ok(())
}
