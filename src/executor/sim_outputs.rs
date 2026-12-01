//! The session's output store (larry#272, ADR 0240), driven by seeds: a kept output read
//! back range by range is the text kept, to the byte; a ref the store never held or let go is
//! refused by name; the store never holds past its bound, and the newest output always stays.
//! The oracle is the text written here. Sources: Codex compact_retained_tool_outputs,
//! CWE-770 (every bound holds), RFC 3629 (a range never splits a character).

#![cfg(test)]

use lgwks_std::seeded::Seeded;

use super::{Outputs, RANGE_BYTES, STORE_BYTES, Unread, reference_of};

/// What a sim returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A seeded text of `bytes` bytes or one less, mixing one- and two-byte characters: one
/// seeded byte picks each character, so the text is infallible to build.
fn text(rng: &mut Seeded, bytes: usize) -> String {
    let mut out = String::with_capacity(bytes);
    while out.len() < bytes.saturating_sub(1) {
        let [byte, ..] = rng.next_u64().to_le_bytes();
        if byte % 5 == 0 {
            out.push('é');
        } else {
            out.push(char::from(b'a'.saturating_add(byte % 26)));
        }
    }
    out
}

/// For every seed, an output of up to a mebibyte read back in seeded ranges from 0 to its
/// end gives back the text whole, each range at most the range bound and on characters.
#[test]
fn sim_every_range_of_a_kept_output_reads_back_whole() -> TestResult {
    for seed in 0..32_u64 {
        let mut rng = Seeded::from_seed(seed);
        let size = usize::try_from(rng.below(1 << 20)?)?.saturating_add(2);
        let written = text(&mut rng, size);
        let mut outputs = Outputs::default();
        let reference = outputs.keep(written.clone());
        assert_eq!(
            reference,
            reference_of(&written),
            "seed {seed}: the ref is the digest"
        );
        let mut read = String::new();
        let mut offset = 0_usize;
        while offset < written.len() {
            let asked = usize::try_from(rng.below(u64::try_from(RANGE_BYTES)?.saturating_mul(2))?)?;
            let shown = outputs.range(&reference, offset, asked.saturating_add(4))?;
            let (head, body) = shown.split_once('\n').ok_or("a range has its head line")?;
            assert!(
                head.starts_with(&format!("ref {reference} bytes {offset}..")),
                "{head}"
            );
            assert!(
                body.len() <= RANGE_BYTES,
                "seed {seed}: a range keeps its bound"
            );
            assert!(!body.is_empty(), "seed {seed}: a range moves on");
            read.push_str(body);
            offset = offset.saturating_add(body.len());
        }
        assert_eq!(read, written, "seed {seed}: the ranges are the output");
        let past = outputs.range(&reference, written.len(), 1);
        assert_eq!(
            past,
            Err(Unread::Past {
                offset: written.len(),
                len: written.len()
            })
        );
    }
    Ok(())
}

/// A range narrower than the character at its offset still shows that whole character,
/// never an empty range the model cannot move past (RFC 3629).
#[test]
fn a_range_narrower_than_its_character_still_shows_it() -> TestResult {
    let mut outputs = Outputs::default();
    let reference = outputs.keep(String::from("éa"));
    let shown = outputs.range(&reference, 0, 1)?;
    assert_eq!(shown, format!("ref {reference} bytes 0..2 of 3\né"));
    Ok(())
}

/// A ref never given is refused by name, and the model is told to run the command again.
#[test]
fn an_unknown_ref_is_refused_by_name() {
    let outputs = Outputs::default();
    let refused = outputs.range("0123456789abcdef", 0, 10);
    assert_eq!(
        refused,
        Err(Unread::Unknown(String::from("0123456789abcdef")))
    );
    let said = Unread::Unknown(String::from("0123456789abcdef")).to_string();
    assert!(said.contains("run the command again"), "{said}");
}

/// Kept past its bound, the store lets the oldest outputs go first, never holds more than
/// [`STORE_BYTES`], and always keeps the newest; the same text kept twice is held once.
#[test]
fn sim_the_store_holds_its_bound_and_lets_the_oldest_go() -> TestResult {
    let mut rng = Seeded::from_seed(7);
    let mut outputs = Outputs::default();
    let mut refs = Vec::new();
    for _ in 0..40 {
        let written = text(&mut rng, 3 << 20);
        let reference = outputs.keep(written.clone());
        assert_eq!(
            outputs.keep(written),
            reference,
            "the same text is one output"
        );
        assert!(outputs.bytes() <= STORE_BYTES, "the store keeps its bound");
        assert!(outputs.range(&reference, 0, 1).is_ok(), "the newest stays");
        refs.push(reference);
    }
    let first = refs.first().ok_or("a first output")?;
    assert_eq!(
        outputs.range(first, 0, 1),
        Err(Unread::Unknown(first.clone()))
    );
    let big = "x".repeat(STORE_BYTES.saturating_add(9));
    let kept = outputs.keep(big);
    assert_eq!(
        outputs.bytes(),
        STORE_BYTES,
        "a text past the bound is kept by its head"
    );
    assert!(
        outputs
            .range(&kept, STORE_BYTES.saturating_sub(1), 1)
            .is_ok()
    );
    Ok(())
}
