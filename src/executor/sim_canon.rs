//! Seeded simulations and refusals of the canonical form (larry#503).
//!
//! Source: RFC 8785 sections 3.1 (I-JSON: no name twice), 3.2.2 (numbers) and 3.2.3 (order),
//! RFC 8259 section 7 (any character may be written as an escape) and CWE-770 (a bound on
//! what a hostile input makes a verifier hold). Requirement proved: every way of writing one
//! value has one canonical form, a text with no one form is refused, and a receipt member or
//! an object past its bound is refused before it is held.

use std::fmt::Write as _;

use lgwks_std::json::{self, Value};
use lgwks_std::seeded::{DrawError, Seeded};

use super::{MAX_MEMBERS, canonical, member};
use crate::executor::receipt::{
    MAX_RECEIPT_BYTES, ReceiptError, key_id_of, seal, seeded_key, verify,
};

/// What every test here returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds each simulation sweeps.
const SEEDS: u64 = 256;

/// Characters the generated text is drawn from: ASCII, every JSON escape, control characters,
/// DEL, the line separator, a private-use character and two beyond the basic plane, whose
/// order by UTF-16 code units is not their order by code point.
const ALPHABET: [char; 16] = [
    'a',
    'Z',
    '0',
    '"',
    '\\',
    '/',
    '\n',
    '\u{0}',
    '\u{1f}',
    '\u{7f}',
    'é',
    '\u{2028}',
    '\u{e000}',
    '\u{fb33}',
    '\u{10000}',
    '😀',
];

/// A value, kept apart from the library's tree so the simulation writes it any way it likes.
enum Drawn {
    /// `null`, `true` or `false`.
    Word(&'static str),
    /// An integer a double holds exactly.
    Integer(i64),
    /// A string.
    Text(String),
    /// An array.
    Array(Vec<Drawn>),
    /// An object with distinct names.
    Object(Vec<(String, Drawn)>),
}

/// Why a simulation could not draw, write or read back a value.
#[derive(Debug, lgwks_macros::Error)]
enum Unwritten {
    /// The seeded stream refused a draw.
    #[error("draw: {0}")]
    Draw(#[from] DrawError),
    /// A count left its integer type.
    #[error("count: {0}")]
    Count(#[from] std::num::TryFromIntError),
    /// A draw named nothing in the list it was drawn for.
    #[error("a draw outside its list")]
    Outside,
    /// The canonicalizer refused a text.
    #[error("form: {0}")]
    Form(#[from] json::Error),
    /// The canonical bytes are not text.
    #[error("text: {0}")]
    Text(#[from] std::string::FromUtf8Error),
    /// A canonical number does not read back as a number.
    #[error("number: {0}")]
    Number(#[from] std::num::ParseFloatError),
    /// An escape could not be written.
    #[error("write: {0}")]
    Write(#[from] std::fmt::Error),
}

/// A seeded string of up to eight characters from [`ALPHABET`].
fn text(stream: &mut Seeded) -> Result<String, Unwritten> {
    let mut drawn = String::new();
    for _ in 0..stream.below(9)? {
        let index = stream.index(ALPHABET.len())?;
        drawn.push(*ALPHABET.get(index).ok_or(Unwritten::Outside)?);
    }
    Ok(drawn)
}

/// A seeded value at most `depth` containers deep.
fn drawn(stream: &mut Seeded, depth: u8) -> Result<Drawn, Unwritten> {
    let kinds = if depth == 0 { 3 } else { 5 };
    Ok(match stream.below(kinds)? {
        0 => Drawn::Word(match stream.below(3)? {
            0 => "null",
            1 => "true",
            _ => "false",
        }),
        1 => {
            let magnitude = i64::try_from(stream.below(1 << 53)?)?;
            Drawn::Integer(if stream.below(2)? == 0 {
                magnitude
            } else {
                magnitude.saturating_neg()
            })
        }
        2 => Drawn::Text(text(stream)?),
        3 => {
            let mut items = Vec::new();
            for _ in 0..stream.below(5)? {
                items.push(drawn(stream, depth.saturating_sub(1))?);
            }
            Drawn::Array(items)
        }
        _ => {
            let mut members: Vec<(String, Drawn)> = Vec::new();
            for _ in 0..stream.below(6)? {
                let name = text(stream)?;
                if members.iter().all(|taken| taken.0 != name) {
                    members.push((name, drawn(stream, depth.saturating_sub(1))?));
                }
            }
            Drawn::Object(members)
        }
    })
}

/// Seeded insignificant whitespace.
fn space(stream: &mut Seeded, out: &mut String) -> Result<(), Unwritten> {
    for _ in 0..stream.below(3)? {
        out.push(match stream.below(4)? {
            0 => ' ',
            1 => '\t',
            2 => '\n',
            _ => '\r',
        });
    }
    Ok(())
}

/// Writes `value` as a string whose characters are each plain or `\u` escaped.
fn loose_text(stream: &mut Seeded, value: &str, out: &mut String) -> Result<(), Unwritten> {
    out.push('"');
    for character in value.chars() {
        let must = character == '"' || character == '\\' || character < ' ';
        if must || stream.below(3)? == 0 {
            let mut units = [0_u16; 2];
            for unit in character.encode_utf16(&mut units) {
                write!(out, "\\u{unit:04x}")?;
            }
        } else {
            out.push(character);
        }
    }
    out.push('"');
    Ok(())
}

/// Writes `value` in one of its many forms: any whitespace, any escapes, any member order.
fn loose(stream: &mut Seeded, value: &Drawn, out: &mut String) -> Result<(), Unwritten> {
    space(stream, out)?;
    match *value {
        Drawn::Word(word) => out.push_str(word),
        Drawn::Integer(integer) => out.push_str(&integer.to_string()),
        Drawn::Text(ref held) => loose_text(stream, held, out)?,
        Drawn::Array(ref items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                loose(stream, item, out)?;
            }
            out.push(']');
        }
        Drawn::Object(ref members) => {
            let mut order: Vec<usize> = (0..members.len()).collect();
            let mut shuffled = Vec::with_capacity(order.len());
            while !order.is_empty() {
                let next = stream.index(order.len())?;
                shuffled.push(order.swap_remove(next));
            }
            out.push('{');
            for (index, position) in shuffled.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                let held = members.get(position).ok_or(Unwritten::Outside)?;
                space(stream, out)?;
                loose_text(stream, &held.0, out)?;
                space(stream, out)?;
                out.push(':');
                loose(stream, &held.1, out)?;
            }
            out.push('}');
        }
    }
    space(stream, out)
}

/// The canonical text of `text`, nothing held apart.
fn form(text: &str) -> Result<String, Unwritten> {
    Ok(String::from_utf8(
        canonical(text, None).map(|held| held.bytes)?,
    )?)
}

#[test]
fn sim_every_way_of_writing_a_value_has_one_canonical_form() -> TestResult {
    for seed in 0..SEEDS {
        let mut stream = Seeded::from_seed(seed);
        let value = drawn(&mut stream, 3)?;
        let (mut first, mut second) = (String::new(), String::new());
        loose(&mut stream, &value, &mut first)?;
        loose(&mut stream, &value, &mut second)?;
        let one = form(&first)?;
        assert_eq!(
            form(&second)?,
            one,
            "seed {seed}: two writings of one value are one form"
        );
        assert_eq!(form(&one)?, one, "seed {seed}: the form is its own form");
        assert_eq!(
            json::from_str::<Value>(&one)?,
            json::from_str::<Value>(&first)?,
            "seed {seed}: the form holds the value"
        );
    }
    Ok(())
}

/// A third party may write a double with more digits than the form needs; both writings must
/// reach the same double, and the form must read back as it.
#[test]
fn sim_a_double_is_read_exactly_and_keeps_its_value() -> TestResult {
    for seed in 0..SEEDS {
        let mut stream = Seeded::from_seed(seed);
        for _ in 0..64 {
            let value = f64::from_bits(stream.next_u64());
            if !value.is_finite() || value == 0.0 {
                continue;
            }
            let one = form(&format!("{value:e}"))?;
            assert_eq!(
                form(&format!("{value:.17e}"))?,
                one,
                "seed {seed}: a longer writing of {value:e} is the same form"
            );
            assert_eq!(
                one.parse::<f64>()?.to_bits(),
                value.to_bits(),
                "seed {seed}: the form of {value:e} is that double"
            );
        }
    }
    Ok(())
}

#[test]
fn numbers_take_the_form_of_the_double_they_are() -> TestResult {
    // RFC 8785 section 3.2.2.3 at the edges of the plain range, and an integer past 2^53,
    // which a reader of doubles rounds.
    for (written, expected) in [
        ("0", "0"),
        ("-0", "0"),
        ("-0.0", "0"),
        ("1.0", "1"),
        ("-7", "-7"),
        ("10.5", "10.5"),
        ("1e20", "100000000000000000000"),
        ("1e21", "1e+21"),
        ("1.5e21", "1.5e+21"),
        ("0.000001", "0.000001"),
        ("1e-7", "1e-7"),
        ("-1.25e-7", "-1.25e-7"),
        // Halfway between two shortest strings: the even one (RFC 8785 appendix B).
        ("1424953923781206.25", "1424953923781206.2"),
        ("9007199254740992", "9007199254740992"),
        ("9007199254740993", "9007199254740992"),
        ("-9007199254740993", "-9007199254740992"),
        ("18446744073709551615", "18446744073709552000"),
    ] {
        assert_eq!(form(written)?, expected, "the form of {written}");
    }
    assert!(
        form("1e400").is_err(),
        "a number no double holds is refused"
    );
    Ok(())
}

#[test]
fn a_text_with_no_one_form_is_refused() -> TestResult {
    for text in [
        r#"{"a":1,"a":1}"#,
        r#"{"b":1,"a":2,"b":3}"#,
        r#"[{"x":{"y":1,"y":2}}]"#,
        r#"{"a":1} {}"#,
        r#"{"a":"\ud800"}"#,
    ] {
        assert!(form(text).is_err(), "{text} has no one canonical form");
    }
    assert!(
        canonical(r#"{"receipt":1,"receipt":2}"#, Some("receipt")).is_err(),
        "the member held apart is refused when it is given twice"
    );
    let held = canonical(
        r#"{"z":{"receipt":1},"receipt":{"b":2,"a":1},"a":0}"#,
        Some("receipt"),
    )?;
    assert_eq!(
        form(r#"{"a":2,"":1}"#)?,
        r#"{"":1,"a":2}"#,
        "the empty name is a name like any other"
    );
    assert_eq!(
        (held.bytes.as_slice(), held.apart.as_deref()),
        (
            br#"{"a":0,"z":{"receipt":1}}"#.as_slice(),
            Some(br#"{"a":1,"b":2}"#.as_slice())
        ),
        "only the top-level member is held apart"
    );
    assert_eq!(
        member(r#"{"a":[1,2],"receipt":{"kid":3},"b":"x"}"#, "receipt")?.as_deref(),
        Some(br#"{"kid":3}"#.as_slice()),
        "one member is read and the others are read past"
    );
    assert_eq!(member("[1]", "receipt")?, None, "an array holds no member");
    Ok(())
}

/// An object of `count` members.
fn wide(count: usize) -> String {
    let members: Vec<String> = (0..count).map(|index| format!("\"m{index}\":0")).collect();
    format!("{{{}}}", members.join(","))
}

#[test]
fn an_object_or_a_receipt_past_its_bound_is_refused() -> TestResult {
    assert!(
        form(&wide(MAX_MEMBERS)).is_ok(),
        "an object at the member bound is read"
    );
    assert!(
        form(&wide(MAX_MEMBERS.saturating_add(1))).is_err(),
        "one member past the bound is refused"
    );

    let key = seeded_key(&mut Seeded::from_seed(503));
    // `{"pad":""}` is ten bytes, so this member is the bound exactly.
    let filled = |extra: usize| {
        let pad = "x".repeat(MAX_RECEIPT_BYTES.saturating_sub(10).saturating_add(extra));
        format!("{{\"receipt\":{{\"pad\":\"{pad}\"}}}}")
    };
    assert_eq!(
        key_id_of(filled(0).as_bytes())?,
        1,
        "a receipt at its bound that names no id is the first key's"
    );
    for refused in [
        key_id_of(filled(1).as_bytes()).map(|_| ()),
        verify(filled(1).as_bytes(), &key.public_key()).map(|_| ()),
    ] {
        assert!(
            matches!(
                refused,
                Err(ReceiptError::OversizeReceipt { len }) if len == MAX_RECEIPT_BYTES.saturating_add(1)
            ),
            "one byte past the receipt bound is refused by its length"
        );
    }

    // A body no verifier could read is never sealed as though one could.
    let members = json::from_str::<Value>(&wide(MAX_MEMBERS.saturating_add(1)))?;
    let body = json::json!({
        "task_id": "t",
        "diff": "",
        "results": [{"argv": ["true"], "exit_code": 0, "timed_out": false}],
        "denied": [],
        "wide": members,
    });
    let (unsealed, accepted) = seal(body, &key, 1);
    assert!(!accepted, "a body with no canonical form is not accepted");
    assert_eq!(
        (unsealed.get("receipt"), unsealed.get("accepted")),
        (None, Some(&Value::Bool(false))),
        "it carries no receipt and claims no success"
    );
    Ok(())
}
