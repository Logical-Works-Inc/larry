//! The streamed payload identity of a display binding (larry#481).
//!
//! Source: the incremental mode of the BLAKE3 specification, section 2: one
//! input gives one digest however it is cut. Requirement proved: every cut of a
//! payload binds the identity of its bytes under the same domain a binding
//! recorded before this change used, so a journaled binding still verifies, and
//! the payload bound admits its own size and refuses one byte past it. One seed
//! draws each length and each cut.

use lgwks_larry::contracts::binding::{
    BindingError, EffectTarget, MAX_BOUND_PAYLOAD_BYTES, PayloadDigest, PayloadHasher,
};
use lgwks_larry::contracts::ids::ContentDigest;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeded payloads.
const SEEDS: u64 = 256;

/// A seeded stream (SplitMix64), the one source of every varying choice.
fn mix(seed: u64) -> u64 {
    let mut value = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

/// The payload identity a target built over `payload` records.
fn recorded(payload: PayloadDigest) -> Result<ContentDigest, Box<dyn std::error::Error>> {
    let target = EffectTarget::new(b"r", b"", b"", b"", payload, b"a")?;
    Ok(*target.fields().get(4).ok_or("no payload identity")?)
}

#[test]
fn sim_every_cut_of_a_payload_binds_the_identity_of_its_bytes() -> TestResult {
    for seed in 0..SEEDS {
        let len = usize::try_from(mix(seed) % 200_000)?;
        let payload: Vec<u8> = mix(seed ^ 1)
            .to_be_bytes()
            .iter()
            .copied()
            .cycle()
            .take(len)
            .collect();
        let mut rest = payload.as_slice();
        let mut hasher = PayloadHasher::start();
        let mut draw = seed;
        while !rest.is_empty() {
            draw = mix(draw);
            let size = usize::try_from(draw % 70_000)?.min(rest.len());
            let (piece, after) = rest.split_at(size);
            hasher = hasher.chunk(piece)?;
            rest = after;
        }
        // The reference: the field domain, the payload's place and its bytes, hashed
        // concatenated, so the digest is written as bare hex.
        let reference =
            lgwks_std::hash::blake3(&[b"larry/e65/field/v1\0\x04", payload.as_slice()].concat());
        assert_eq!(
            recorded(hasher.finish())?.to_string(),
            reference.to_hex(),
            "seed {seed} len {len}"
        );
    }
    Ok(())
}

#[test]
fn a_payload_at_its_bound_binds_and_one_byte_past_it_is_refused() -> TestResult {
    let piece = vec![7_u8; 1_048_576];
    let pieces = MAX_BOUND_PAYLOAD_BYTES
        .checked_div(piece.len())
        .ok_or("an empty piece")?;
    let mut hasher = PayloadHasher::start();
    for _ in 0..pieces {
        hasher = hasher.chunk(&piece)?;
    }
    let full = hasher.chunk(b"")?;
    let refused = full.chunk(b"x").map(PayloadHasher::finish);
    assert_eq!(refused, Err(BindingError::PayloadTooLarge));
    assert_eq!(
        BindingError::PayloadTooLarge.to_string(),
        "the effect payload exceeds 268435456 bytes"
    );
    Ok(())
}
