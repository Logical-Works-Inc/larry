//! The RFC 8785 canonical bytes of a JSON text, written as the text is parsed, with no value
//! tree (larry#503). Literals and strings are written as ECMAScript writes them (section 3.2.2,
//! and serde_json's escapes are that set), numbers as its `Number::toString` does, and the
//! names of an object in the order of their UTF-16 code units (section 3.2.3). A name given
//! twice is refused, because the RFC takes I-JSON alone (section 3.1).

use std::fmt;
use std::io::Write as _;
use std::ops::Range;

use lgwks_std::json;
use lgwks_std::json::serde::de::{
    DeserializeSeed, Deserializer, Error as DeError, IgnoredAny, MapAccess, SeqAccess, Visitor,
};

/// The most members one object may hold. A report's objects have a fixed shape of a few dozen
/// names; the bound keeps the names held for sorting from growing with a hostile input.
pub(super) const MAX_MEMBERS: usize = 4_096;

/// The largest integer a double holds with every smaller one, `2^53`.
const EXACT_INTEGER: u64 = 1 << 53;

/// The canonical bytes of one text, with one of its top-level members held apart.
pub(super) struct Canonical {
    /// The canonical bytes of the value, without the member held apart.
    pub(super) bytes: Vec<u8>,
    /// The canonical bytes of that member's value, when the text has it.
    pub(super) apart: Option<Vec<u8>>,
}

/// The canonical bytes of `text`, with the top-level member `apart` names held apart. `None`
/// holds nothing apart: no name can stand for that, because the empty name is a name.
///
/// # Errors
///
/// The parser's own error for a text that is not one JSON value, and its custom one for a name
/// given twice or an object past [`MAX_MEMBERS`].
pub(super) fn canonical(text: &str, apart: Option<&str>) -> Result<Canonical, json::Error> {
    read(text, apart, Others::Kept)
}

/// The canonical bytes of the top-level member `name` of `text`, reading past every other
/// member without keeping it.
///
/// # Errors
///
/// As [`canonical`].
pub(super) fn member(text: &str, name: &str) -> Result<Option<Vec<u8>>, json::Error> {
    Ok(read(text, Some(name), Others::Skipped)?.apart)
}

/// Whether the members beside the one held apart are written or read past.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Others {
    /// Written into the canonical bytes.
    Kept,
    /// Parsed and dropped.
    Skipped,
}

/// Parses the one value `text` holds into its canonical bytes.
fn read(text: &str, apart: Option<&str>, others: Others) -> Result<Canonical, json::Error> {
    let mut reader = json::Deserializer::from_str(text);
    // The canonical form of a compact report is no longer than the report, so one allocation
    // holds it; a page nothing is written to is never resident.
    let mut bytes = Vec::with_capacity(match others {
        Others::Kept => text.len(),
        Others::Skipped => 0,
    });
    let mut held = None;
    Writer {
        out: &mut bytes,
        apart: apart.map(|name| Apart {
            name,
            held: &mut held,
            others,
        }),
    }
    .deserialize(&mut reader)?;
    reader.end()?;
    Ok(Canonical { bytes, apart: held })
}

/// The top-level member a parse holds apart.
struct Apart<'parse> {
    /// Its name.
    name: &'parse str,
    /// Where its canonical bytes go.
    held: &'parse mut Option<Vec<u8>>,
    /// What happens to the members beside it.
    others: Others,
}

/// Writes the canonical bytes of the value the parser hands it.
struct Writer<'parse> {
    /// The canonical bytes so far.
    out: &'parse mut Vec<u8>,
    /// Set on the top-level value alone.
    apart: Option<Apart<'parse>>,
}

impl<'de> DeserializeSeed<'de> for Writer<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Writer<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: DeError>(self) -> Result<(), E> {
        self.out.extend_from_slice(b"null");
        Ok(())
    }

    fn visit_bool<E: DeError>(self, value: bool) -> Result<(), E> {
        self.out
            .extend_from_slice(if value { b"true" } else { b"false" });
        Ok(())
    }

    fn visit_u64<E: DeError>(self, value: u64) -> Result<(), E> {
        integer(self.out, &value.to_string(), value)
    }

    fn visit_i64<E: DeError>(self, value: i64) -> Result<(), E> {
        integer(self.out, &value.to_string(), value.unsigned_abs())
    }

    fn visit_f64<E: DeError>(self, value: f64) -> Result<(), E> {
        double(self.out, value)
    }

    fn visit_str<E: DeError>(self, value: &str) -> Result<(), E> {
        string(self.out, value)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        self.out.push(b'[');
        let first = self.out.len();
        loop {
            let before = self.out.len();
            if before > first {
                self.out.push(b',');
            }
            let item = Writer {
                out: &mut *self.out,
                apart: None,
            };
            if items.next_element_seed(item)?.is_none() {
                self.out.truncate(before);
                break;
            }
        }
        self.out.push(b']');
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let Writer { out, mut apart } = self;
        out.push(b'{');
        let first = out.len();
        let mut members: Vec<(String, Range<usize>)> = Vec::new();
        while let Some(name) = map.next_key::<String>()? {
            match apart.as_mut() {
                Some(held) if held.name == name => {
                    let mut bytes = Vec::new();
                    map.next_value_seed(Writer {
                        out: &mut bytes,
                        apart: None,
                    })?;
                    if held.held.replace(bytes).is_some() {
                        return Err(A::Error::custom(format_args!(
                            "the name {name:?} is given twice"
                        )));
                    }
                    continue;
                }
                Some(held) if held.others == Others::Skipped => {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
                _ => {}
            }
            if members.len() >= MAX_MEMBERS {
                return Err(A::Error::custom(format_args!(
                    "an object holds more than {MAX_MEMBERS} members"
                )));
            }
            if out.len() > first {
                out.push(b',');
            }
            let start = out.len();
            string(out, &name)?;
            out.push(b':');
            map.next_value_seed(Writer {
                out: &mut *out,
                apart: None,
            })?;
            members.push((name, start..out.len()));
        }
        sort_members(out, first, members)?;
        out.push(b'}');
        Ok(())
    }
}

/// Puts the members written from `first` on into the order of their names' UTF-16 code units,
/// and refuses a name given twice. Members already in order are left where they are.
fn sort_members<E: DeError>(
    out: &mut Vec<u8>,
    first: usize,
    mut members: Vec<(String, Range<usize>)>,
) -> Result<(), E> {
    let ordered =
        members.is_sorted_by(|left, right| left.0.encode_utf16().le(right.0.encode_utf16()));
    members.sort_by(|left, right| left.0.encode_utf16().cmp(right.0.encode_utf16()));
    for pair in members.windows(2) {
        if let &[(ref left, _), (ref right, _)] = pair
            && left == right
        {
            return Err(E::custom(format_args!("the name {left:?} is given twice")));
        }
    }
    if ordered {
        return Ok(());
    }
    let written = out.split_off(first);
    for (index, (_, span)) in members.into_iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        let member = span
            .start
            .checked_sub(first)
            .zip(span.end.checked_sub(first))
            .and_then(|(start, end)| written.get(start..end))
            .ok_or_else(|| E::custom("a member lies outside its object"))?;
        out.extend_from_slice(member);
    }
    Ok(())
}

/// Writes `value` as ECMAScript's `JSON.stringify` writes a string.
fn string<E: DeError>(out: &mut Vec<u8>, value: &str) -> Result<(), E> {
    json::to_writer(out, value).map_err(E::custom)
}

/// Writes an integer: its own digits while a double holds it exactly, else the number the
/// double it rounds to is written as, which is what the RFC's reader of doubles would sign.
fn integer<E: DeError>(out: &mut Vec<u8>, digits: &str, magnitude: u64) -> Result<(), E> {
    if magnitude <= EXACT_INTEGER {
        out.extend_from_slice(digits.as_bytes());
        return Ok(());
    }
    double(out, digits.parse::<f64>().map_err(E::custom)?)
}

/// Writes `value` as ECMAScript's `Number::toString` does (RFC 8785 section 3.2.2.3): its
/// shortest digits, plain from `1e-6` below `1e21`, else with an exponent.
fn double<E: DeError>(out: &mut Vec<u8>, value: f64) -> Result<(), E> {
    if !value.is_finite() {
        return Err(E::custom(
            "a number that is not finite has no canonical form",
        ));
    }
    if value == 0.0 {
        out.push(b'0');
        return Ok(());
    }
    if value.is_sign_negative() {
        out.push(b'-');
    }
    let written = shortest(value.abs()).map_err(E::custom)?;
    let (mantissa, exponent) = written
        .split_once('e')
        .ok_or_else(|| E::custom("a double printed with no exponent"))?;
    let digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).collect();
    let count = i32::try_from(digits.len()).map_err(E::custom)?;
    let point = exponent
        .parse::<i32>()
        .map_err(E::custom)?
        .saturating_add(1);
    match point {
        1..=21 if count <= point => {
            out.extend_from_slice(&digits);
            zeros(out, point.saturating_sub(count))?;
        }
        1..=21 => {
            let (whole, fraction) = digits
                .split_at_checked(usize::try_from(point).map_err(E::custom)?)
                .ok_or_else(|| E::custom("a point past the digits"))?;
            out.extend_from_slice(whole);
            out.push(b'.');
            out.extend_from_slice(fraction);
        }
        -5..=0 => {
            out.extend_from_slice(b"0.");
            zeros(out, point.saturating_neg())?;
            out.extend_from_slice(&digits);
        }
        _ => {
            let (lead, rest) = digits
                .split_at_checked(1)
                .ok_or_else(|| E::custom("a double with no digit"))?;
            out.extend_from_slice(lead);
            if !rest.is_empty() {
                out.push(b'.');
                out.extend_from_slice(rest);
            }
            let power = point.saturating_sub(1);
            let sign = if power < 0 { "" } else { "+" };
            write!(out, "e{sign}{power}").map_err(E::custom)?;
        }
    }
    Ok(())
}

/// `value` as `d[.ddd]e[-]x`, with the fewest digits that read back as it. Where two such
/// strings are equally near it, ECMAScript takes the even one and `{:e}` need not: the same
/// count of digits rounded again from the exact value does.
fn shortest(value: f64) -> Result<String, std::num::ParseFloatError> {
    let fewest = format!("{value:e}");
    let places = fewest
        .bytes()
        .take_while(|byte| *byte != b'e')
        .filter(u8::is_ascii_digit)
        .count()
        .saturating_sub(1);
    let nearest = format!("{value:.places$e}");
    Ok(if nearest.parse::<f64>()?.to_bits() == value.to_bits() {
        nearest
    } else {
        fewest
    })
}

/// Writes `count` zeros.
fn zeros<E: DeError>(out: &mut Vec<u8>, count: i32) -> Result<(), E> {
    let count = usize::try_from(count).map_err(E::custom)?;
    out.resize(out.len().saturating_add(count), b'0');
    Ok(())
}

#[cfg(test)]
#[path = "sim_canon.rs"]
mod sim;
