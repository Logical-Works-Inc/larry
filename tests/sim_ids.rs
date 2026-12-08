//! No identifier is the nil or the max UUID (larry#480).
//! Source: RFC 9562 sections 5.9 and 5.10 reserve both values. Requirement proved: every way
//! to build every identifier type (bytes, text, serde) refuses both, typed, and admits any
//! other value whatever its version bits, because recorded ids are random or BLAKE3 bytes.

use std::fmt::{Debug, Display};
use std::str::FromStr;

use lgwks_larry::contracts::error::IdError;
use lgwks_larry::contracts::ids::{
    CommandId, EffectId, OperationId, RunId, TenantId, WorkerId, WorkspaceId,
};
use lgwks_std::json::serde::Serialize;
use lgwks_std::json::serde::de::DeserializeOwned;
use lgwks_std::seeded::Seeded;

/// What the test returns.
type Outcome = Result<(), Box<dyn std::error::Error>>;

/// The reserved values: the bytes, every spelling the parser reads, and what the refusal says.
const RESERVED: [([u8; 16], [&str; 2], &str); 2] = [
    (
        [0x00; 16],
        [
            "00000000-0000-0000-0000-000000000000",
            "00000000-0000-0000-0000-000000000000",
        ],
        "identifier is the nil UUID, which names nothing",
    ),
    (
        [0xff; 16],
        [
            "ffffffff-ffff-ffff-ffff-ffffffffffff",
            "FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF",
        ],
        "identifier is the max UUID, which names nothing",
    ),
];

/// Sixteen bytes that are neither reserved value: drawn whole, or one bit off a
/// reserved value, where a wrong comparison turns.
fn admissible(rng: &mut Seeded) -> Result<[u8; 16], Box<dyn std::error::Error>> {
    let base = match rng.below(3)? {
        0 => {
            let high = rng.below(u64::MAX)?.to_be_bytes();
            let low = rng.below(u64::MAX)?.to_be_bytes();
            let mut raw = [0_u8; 16];
            for (to, from) in raw.iter_mut().zip(high.into_iter().chain(low)) {
                *to = from;
            }
            return Ok(raw);
        }
        1 => 0x00,
        _ => 0xff,
    };
    let mut raw = [base; 16];
    let at = usize::try_from(rng.below(16)?)?;
    let bit = u8::try_from(rng.below(8)?)?;
    let byte = raw.get_mut(at).ok_or("a byte index under sixteen")?;
    *byte ^= 1_u8
        .checked_shl(u32::from(bit))
        .ok_or("a bit under eight")?;
    Ok(raw)
}

/// Drives one identifier type through every door with the reserved values and
/// `draws` seeded admissible ones.
fn every_door<T>(kind: &str, from_bytes: fn([u8; 16]) -> Result<T, IdError>, draws: u64) -> Outcome
where
    T: FromStr<Err = IdError> + Display + Serialize + DeserializeOwned + PartialEq + Debug,
{
    for (raw, spellings, said) in RESERVED {
        let built = from_bytes(raw);
        assert!(
            matches!(built, Err(IdError::Nil | IdError::Max)),
            "{kind}: bytes {raw:?} are refused typed: {built:?}"
        );
        assert_eq!(
            built.err().map(|cause| cause.to_string()).as_deref(),
            Some(said),
            "{kind}: the refusal names which reserved value"
        );
        for text in spellings {
            let parsed = text.parse::<T>();
            assert_eq!(
                parsed.err().map(|cause| cause.to_string()).as_deref(),
                Some(said),
                "{kind}: text {text} is refused typed"
            );
            let decoded = lgwks_std::json::from_str::<T>(&format!("\"{text}\""));
            let refusal = decoded.err().map(|cause| cause.to_string());
            assert!(
                refusal.as_deref().is_some_and(|line| line.contains(said)),
                "{kind}: serde refuses {text} for the same reason: {refusal:?}"
            );
        }
    }
    for seed in 0..draws {
        let mut rng = Seeded::from_seed(seed);
        let raw = admissible(&mut rng)?;
        let built = from_bytes(raw)?;
        let text = built.to_string();
        assert_eq!(
            text.parse::<T>()?,
            built,
            "{kind} seed {seed}: text reads back"
        );
        let wire = lgwks_std::json::to_string(&built)?;
        assert_eq!(
            lgwks_std::json::from_str::<T>(&wire)?,
            built,
            "{kind} seed {seed}: the wire reads back"
        );
    }
    Ok(())
}

/// Every identifier type refuses the nil and max UUID by bytes, text and serde,
/// and admits 1,024 seeded values of any version, near-reserved ones included.
#[test]
fn sim_a_reserved_uuid_is_refused_by_every_id_type() -> Outcome {
    every_door::<TenantId>("tenant", TenantId::from_bytes, 1024)?;
    every_door::<RunId>("run", RunId::from_bytes, 1024)?;
    every_door::<WorkspaceId>("workspace", WorkspaceId::from_bytes, 1024)?;
    every_door::<WorkerId>("worker", WorkerId::from_bytes, 1024)?;
    every_door::<CommandId>("command", CommandId::from_bytes, 1024)?;
    every_door::<EffectId>("effect", EffectId::from_bytes, 1024)?;
    every_door::<OperationId>("operation", OperationId::from_bytes, 1024)?;
    let mut rng = Seeded::from_seed(1024);
    for _ in 0..64 {
        let operation = OperationId::from_bytes(admissible(&mut rng)?)?;
        assert_eq!(
            EffectId::of_operation(operation).as_bytes(),
            operation.as_bytes(),
            "an effect is named by its operation's bytes"
        );
    }
    Ok(())
}
