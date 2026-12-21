//! Identity at the contracts door: what text names an identifier, and what a terminal receipt's
//! digest binds.
//!
//! Sources: RFC 9562 (the canonical hyphenated form; sections 5.9 and 5.10 reserve nil and max),
//! CWE-20 (hostile identity text), CWE-345 (a digest that binds fewer fields than the record
//! holds) and Cell 04 (a terminal receipt is immutable). One seed draws every world.

use std::fmt::{Debug, Display};
use std::str::FromStr;

use lgwks_larry::contracts::effect::{TerminalDisposition, TerminalReceipt};
use lgwks_larry::contracts::error::IdError;
use lgwks_larry::contracts::ids::{
    CommandId, EffectId, OperationId, RunId, TenantId, WorkerId, WorkspaceId,
};
use lgwks_std::json;
use lgwks_std::json::serde::de::DeserializeOwned;
use lgwks_std::seeded::Seeded;

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Seeds each simulation draws.
const SEEDS: u64 = 300;

/// The characters a paste, a password manager or an attacker puts into identifier text: a
/// newline, a space, a zero-width space, a byte-order mark, a NUL, a full-width digit, an Arabic
/// digit, the Turkish dotted capital I, a brace, a hyphen, a percent sign and a next-line mark.
const HOSTILE: [&str; 12] = [
    "\n", " ", "\u{200b}", "\u{feff}", "\0", "\u{ff11}", "\u{661}", "\u{130}", "{", "-", "%",
    "\u{85}",
];

/// Sixteen drawn bytes.
fn drawn_bytes(rng: &mut Seeded) -> Outcome<[u8; 16]> {
    let mut bytes = [0_u8; 16];
    for slot in &mut bytes {
        *slot = u8::try_from(rng.below(256)?)?;
    }
    Ok(bytes)
}

/// The canonical text of `bytes`: lower-case hex in the 8-4-4-4-12 shape.
fn canonical(bytes: [u8; 16]) -> Outcome<String> {
    let mut text = String::new();
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        for nibble in [byte >> 4, byte & 15] {
            text.push(
                char::from_digit(u32::from(nibble), 16).ok_or("a nibble is not a hex digit")?,
            );
        }
    }
    Ok(text)
}

/// The texts a fool might type for the identifier whose canonical text is `text`.
fn hostile_variants(rng: &mut Seeded, text: &str) -> Outcome<Vec<String>> {
    let mut found = vec![
        format!("{text}\n"),
        format!("{text}\r\n"),
        format!(" {text}"),
        format!("{text} "),
        format!("{{{text}}}"),
        format!("urn:uuid:{text}"),
        text.replace('-', ""),
        format!("\"{text}\""),
        text.repeat(2),
        String::new(),
    ];
    let glyphs = u64::try_from(HOSTILE.len())?;
    for _ in 0..6 {
        let glyph = HOSTILE
            .get(usize::try_from(rng.below(glyphs)?)?)
            .ok_or("no glyph")?;
        let place = usize::try_from(rng.below(u64::try_from(text.len())?.saturating_add(1))?)?;
        let (head, tail) = text.split_at(place);
        found.push(format!("{head}{glyph}{tail}"));
        if let Some(rest) = tail.get(1..) {
            found.push(format!("{head}{glyph}{rest}"));
        }
    }
    let cut = usize::try_from(rng.below(u64::try_from(text.len())?)?)?;
    found.push(text.get(..cut).ok_or("cut")?.to_owned());
    found.push(text.get(cut..).ok_or("cut")?.to_owned());
    Ok(found)
}

/// Drives one identifier kind through every hostile spelling of one drawn identity.
fn drive_kind<T>(seed: u64, from_bytes: fn([u8; 16]) -> Result<T, IdError>) -> Outcome
where
    T: FromStr<Err = IdError> + Display + Debug + PartialEq + DeserializeOwned,
{
    let mut rng = Seeded::from_seed(seed);
    let bytes = drawn_bytes(&mut rng)?;
    let Ok(identity) = from_bytes(bytes) else {
        return Ok(());
    };
    let text = canonical(bytes)?;
    assert_eq!(
        identity.to_string(),
        text,
        "seed {seed}: display is canonical"
    );
    let parsed = text.parse::<T>()?;
    assert_eq!(parsed, identity, "seed {seed}: canonical text parses");
    for variant in hostile_variants(&mut rng, &text)? {
        // Whatever is accepted names exactly this identifier and nothing else: the only other
        // spelling is the same 36 characters in capitals. Anything else is refused.
        if let Ok(parsed) = variant.parse::<T>() {
            assert!(
                variant.eq_ignore_ascii_case(&text) && parsed == identity,
                "seed {seed}: {variant:?} was accepted as {parsed:?}"
            );
        }
        let stored: Result<T, _> = json::from_str(&json::to_string(&variant)?);
        if let Ok(parsed) = stored {
            assert!(
                variant.eq_ignore_ascii_case(&text) && parsed == identity,
                "seed {seed}: a stored {variant:?} decoded as {parsed:?}"
            );
        }
    }
    Ok(())
}

/// A person pastes an identifier with a trailing newline, a password manager wraps it in
/// braces, a chat client adds a zero-width space, an attacker spells it in full-width digits:
/// for every identifier kind only the one hyphenated spelling (either case) names an identity,
/// and display reads back as itself.
#[test]
fn sim_only_the_canonical_spelling_names_an_identifier_for_every_kind() -> Outcome {
    for seed in 0..SEEDS {
        drive_kind::<TenantId>(seed, TenantId::from_bytes)?;
        drive_kind::<RunId>(seed, RunId::from_bytes)?;
        drive_kind::<OperationId>(seed, OperationId::from_bytes)?;
        drive_kind::<WorkerId>(seed, WorkerId::from_bytes)?;
        drive_kind::<EffectId>(seed, EffectId::from_bytes)?;
        drive_kind::<CommandId>(seed, CommandId::from_bytes)?;
        drive_kind::<WorkspaceId>(seed, WorkspaceId::from_bytes)?;
    }
    Ok(())
}

/// Two callers can name the nil or the max identifier without ever being given it. Whatever the
/// spelling or the kind, from bytes, from text and from a stored record, both are refused by
/// name.
#[test]
fn sim_the_nil_and_the_max_identifier_are_refused_in_every_door_and_every_kind() {
    let nil = "00000000-0000-0000-0000-000000000000";
    let max = "ffffffff-ffff-ffff-ffff-ffffffffffff";
    macro_rules! refused_for {
        ($($kind:ident),+) => {$(
            assert!(matches!($kind::from_bytes([0; 16]), Err(IdError::Nil)), "nil bytes");
            assert!(matches!($kind::from_bytes([255; 16]), Err(IdError::Max)), "max bytes");
            assert!(matches!(nil.parse::<$kind>(), Err(IdError::Nil)), "nil text");
            assert!(matches!(max.parse::<$kind>(), Err(IdError::Max)), "max text");
            assert!(
                matches!(max.to_uppercase().parse::<$kind>(), Err(IdError::Max)),
                "max text in capitals"
            );
            assert!(json::from_str::<$kind>(&format!("\"{nil}\"")).is_err(), "nil stored");
            assert!(json::from_str::<$kind>(&format!("\"{max}\"")).is_err(), "max stored");
            assert!(json::from_str::<$kind>("0").is_err(), "a number is no identifier");
            assert!(json::from_str::<$kind>("null").is_err(), "null is no identifier");
        )+};
    }
    refused_for!(
        TenantId,
        RunId,
        OperationId,
        WorkerId,
        EffectId,
        CommandId,
        WorkspaceId
    );
}

/// The four dispositions a receipt can close an effect with.
const DISPOSITIONS: [TerminalDisposition; 4] = [
    TerminalDisposition::Succeeded,
    TerminalDisposition::Failed,
    TerminalDisposition::UnknownPermanent,
    TerminalDisposition::Compensated,
];

/// A receipt for the three identities in the roles given.
fn receipt(
    operation: [u8; 16],
    run: [u8; 16],
    tenant: [u8; 16],
    disposition: TerminalDisposition,
) -> Outcome<TerminalReceipt> {
    Ok(TerminalReceipt::publish(
        OperationId::from_bytes(operation)?,
        RunId::from_bytes(run)?,
        TenantId::from_bytes(tenant)?,
        disposition,
    ))
}

/// `bytes` with one bit of one byte flipped.
fn flipped(bytes: [u8; 16], byte: usize, bit: u32) -> Outcome<[u8; 16]> {
    let mut changed = bytes;
    let slot = changed.get_mut(byte).ok_or("no such byte")?;
    *slot ^= 1_u8.checked_shl(bit).ok_or("no such bit")?;
    Ok(changed)
}

/// An agent confuses the operation with the run and the tenant, replays a receipt with a
/// different verdict, or flips one bit of one identity: a receipt's digest binds all four
/// fields and which role each identity plays, the same four fields always give the same digest,
/// and publishing a later verdict leaves the first receipt as it was.
#[test]
fn sim_a_receipt_digest_binds_every_field_and_every_role_and_never_changes() -> Outcome {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let (mut one, mut two, mut three) = (
            drawn_bytes(&mut rng)?,
            drawn_bytes(&mut rng)?,
            drawn_bytes(&mut rng)?,
        );
        // Three identities that differ in the first byte, so no two collide.
        for (bytes, first) in [(&mut one, 0x11), (&mut two, 0x22), (&mut three, 0x33)] {
            *bytes.first_mut().ok_or("no first byte")? = first;
        }
        let mut seen: Vec<(String, TerminalReceipt)> = Vec::new();
        for (first, second, third) in [
            (one, two, three),
            (one, three, two),
            (two, one, three),
            (two, three, one),
            (three, one, two),
            (three, two, one),
        ] {
            for disposition in DISPOSITIONS {
                let made = receipt(first, second, third, disposition)?;
                let again = receipt(first, second, third, disposition)?;
                assert_eq!(
                    made, again,
                    "seed {seed}: the same fields, the same receipt"
                );
                assert_eq!(made.digest(), again.digest(), "seed {seed}: and digest");
                assert_eq!(made.disposition(), disposition, "seed {seed}: disposition");
                assert_eq!(
                    made.operation().as_bytes(),
                    &first,
                    "seed {seed}: operation"
                );
                assert_eq!(made.run().as_bytes(), &second, "seed {seed}: run");
                assert_eq!(made.tenant().as_bytes(), &third, "seed {seed}: tenant");
                let stored: TerminalReceipt = json::from_str(&json::to_string(&made)?)?;
                assert_eq!(stored, made, "seed {seed}: a stored receipt reads back");
                let label = format!("{first:?}/{second:?}/{third:?}/{disposition:?}");
                for &(ref other_label, other) in &seen {
                    assert_ne!(
                        other.digest(),
                        made.digest(),
                        "seed {seed}: {other_label} and {label} share a digest"
                    );
                }
                seen.push((label, made));
            }
        }
        // One flipped bit of any one identity is another receipt.
        let base = receipt(one, two, three, TerminalDisposition::Succeeded)?;
        let (byte, bit) = (
            usize::try_from(rng.below(16)?)?,
            u32::try_from(rng.below(8)?)?,
        );
        for other in [
            receipt(
                flipped(one, byte, bit)?,
                two,
                three,
                TerminalDisposition::Succeeded,
            )?,
            receipt(
                one,
                flipped(two, byte, bit)?,
                three,
                TerminalDisposition::Succeeded,
            )?,
            receipt(
                one,
                two,
                flipped(three, byte, bit)?,
                TerminalDisposition::Succeeded,
            )?,
        ] {
            assert_ne!(other.digest(), base.digest(), "seed {seed}: a flipped bit");
        }
        // A later verdict is its own receipt; the first one is untouched.
        let later = receipt(one, two, three, TerminalDisposition::Failed)?;
        assert_eq!(
            base.disposition(),
            TerminalDisposition::Succeeded,
            "seed {seed}: kept"
        );
        assert_ne!(
            later.digest(),
            base.digest(),
            "seed {seed}: the later verdict is new"
        );
    }
    Ok(())
}

/// What the algebra may never reach for: a clock, entropy, the file system, the network, the
/// environment, a process or a thread.
const FORBIDDEN: [&str; 13] = [
    "SystemTime::now",
    "Instant::now",
    "::random",
    "getrandom",
    "std::fs",
    "std::net",
    "std::env",
    "std::process",
    "std::thread",
    "thread::sleep",
    "io::Read",
    "io::Write",
    "tokio",
];

/// Every non-test source line under `dir`, comments left out, with its file.
fn contract_code(dir: &std::path::Path, found: &mut Vec<(String, String)>) -> Outcome {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            contract_code(&path, found)?;
            continue;
        }
        let name = path.display().to_string();
        if !name.ends_with(".rs") || name.ends_with("tests.rs") {
            continue;
        }
        for line in std::fs::read_to_string(&path)?.lines() {
            if line.trim_start().starts_with("#[cfg(test)]") {
                break;
            }
            if !line.trim_start().starts_with("//") {
                found.push((name.clone(), line.to_owned()));
            }
        }
    }
    Ok(())
}

/// The contracts layer promises the algebra stays pure to be replayable: it owns no tenant
/// state, reads no clock, draws no entropy and performs no I/O. A helper added in a hurry that
/// reads the wall clock or opens a file would make a replay differ from the live run.
#[test]
fn sim_the_contracts_layer_reaches_for_no_clock_no_entropy_and_no_io() -> Outcome {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/contracts");
    let mut code = Vec::new();
    contract_code(&root, &mut code)?;
    assert!(
        code.len() > 1_000,
        "the scan read only {} lines",
        code.len()
    );
    for entry in &code {
        let (file, line) = (&entry.0, &entry.1);
        for word in FORBIDDEN {
            assert!(
                !line.contains(word),
                "{file}: `{word}` in the pure contracts layer: {line}"
            );
        }
    }
    Ok(())
}
