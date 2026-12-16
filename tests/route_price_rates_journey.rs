//! The rate grammar of `larry route price` after it moved out of the evaluator (larry#903): what a
//! person types as dollars per million tokens, pasted, mistyped or generated, is stored as exactly
//! the micro-dollars it says or refused as exactly the one thing wrong with it, and a refusal
//! changes nothing. The oracle is the written grammar (ASCII digits, an optional dot and one to
//! six more, at most 10,000 dollars) computed in 64-bit arithmetic here, not the code's own
//! rules.
//!
//! Source: the route price grammar (larry#204) and Unicode White_Space for the trim a paste gets.

#[path = "support/route_key.rs"]
mod route_key;
#[path = "support/temp_dir.rs"]
mod temp_dir;

use std::error::Error;
use std::path::Path;

use lgwks_larry::executor::routes::{self, PriceFault, RouteCliError};
use lgwks_std::json::{self, Value};
use lgwks_std::seeded::Seeded;
use temp_dir::TempDir;

/// What every journey here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Micro-dollars in a dollar.
const MICRO: u64 = 1_000_000;

/// The most a rate may be, in micro-dollars: 10,000 dollars.
const CEILING: u64 = 10_000_000_000;

/// Whole parts a hand or a paste produces, good and bad.
const WHOLES: [&str; 21] = [
    "0",
    "1",
    "15",
    "007",
    "9999",
    "10000",
    "10001",
    "99999999999999999999",
    "18446744073709551615",
    "18446744073709551616",
    "",
    "\u{ff11}\u{ff12}",
    "\u{663}",
    "+1",
    "-1",
    "1e3",
    "0x10",
    "1_000",
    "1,5",
    "NaN",
    "inf",
];

/// What stands where the dot belongs.
const MARKS: [&str; 8] = [".", ".", ".", "", ",", "..", "\u{ff0e}", "\u{66b}"];

/// Fraction parts, good and bad.
const FRACTIONS: [&str; 14] = [
    "0", "30", "300000", "3000000", "0000001", "000001", "999999", "000000", "", "1234567",
    "\u{663}", "\u{ff15}", "5e1", "-1",
];

/// What wraps a paste: white space the trim removes and invisible characters it does not.
const WRAPS: [&str; 11] = [
    "", "", "", " ", "\t", "\n", "\u{a0}", "\u{3000}", "\u{85}", "\u{200b}", "\u{feff}",
];

/// Whole parts of a rate a person means.
const MEANT_WHOLES: [&str; 8] = [
    "0",
    "1",
    "15",
    "007",
    "9999",
    "10000",
    "10001",
    "99999999999999999999",
];

/// Fraction parts of a rate a person means.
const MEANT_FRACTIONS: [&str; 7] = [
    "0", "30", "300000", "0000001", "000001", "999999", "1234567",
];

/// The white space a paste adds to a rate a person means.
const MEANT_WRAPS: [&str; 8] = ["", "", " ", "\t", "\n", "\u{a0}", "\u{3000}", "\u{85}"];

/// Why the grammar refuses a rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// Not digits, or digits with a dot and digits.
    Malformed,
    /// More than six fraction digits.
    TooPrecise,
    /// Above the ceiling, or too long for any integer.
    TooLarge,
}

/// The micro-dollars `raw` says, or why not, by the written grammar.
fn reference(raw: &str) -> Result<u64, Why> {
    let text = raw.trim_matches(char::is_whitespace);
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    let plain = |part: &str| !part.is_empty() && part.chars().all(|digit| digit.is_ascii_digit());
    if !plain(whole) || fraction.is_some_and(|part| !plain(part)) {
        return Err(Why::Malformed);
    }
    let mut digits = String::new();
    if let Some(part) = fraction {
        digits.push_str(part);
    }
    let fraction = digits.as_str();
    if fraction.chars().count() > 6 {
        return Err(Why::TooPrecise);
    }
    let mut dollars: u64 = 0;
    for digit in whole.chars() {
        let value = u64::from(digit.to_digit(10).ok_or(Why::Malformed)?);
        dollars = dollars.saturating_mul(10).saturating_add(value).min(10_001);
    }
    let mut cents: u64 = 0;
    for position in 0..6 {
        let value = match fraction.chars().nth(position) {
            Some(digit) => u64::from(digit.to_digit(10).ok_or(Why::Malformed)?),
            None => 0,
        };
        cents = cents.saturating_mul(10).saturating_add(value);
    }
    let micro = dollars.saturating_mul(MICRO).saturating_add(cents);
    if micro > CEILING {
        return Err(Why::TooLarge);
    }
    Ok(micro)
}

/// `larry route <args>` over `state`, in this process, as the shipped binary's door runs it.
fn route(state: &Path, args: &[&str]) -> Result<String, RouteCliError> {
    let mut out = Vec::new();
    routes::run(
        |name| (name == "LARRY_STATE_DIR").then(|| state.to_string_lossy().into_owned()),
        args,
        &mut out,
    )?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// A state directory holding one route, `flash`, at price revision 1.
fn stocked() -> Result<TempDir, Box<dyn Error>> {
    let state = TempDir::new()?;
    let key = route_key::key_env(state.path(), "RATE")?;
    route(
        state.path(),
        &[
            "add",
            "flash",
            "--url",
            "https://gateway.test:8443/v1",
            "--model",
            "model-a",
            "--key-env",
            &key,
            "--residency",
            "CA",
            "--default",
        ],
    )?;
    Ok(state)
}

/// The route's stored revision and the two rates, as `list --json` prints them.
fn held(state: &Path) -> Result<(u64, u64, u64), Box<dyn Error>> {
    let listed: Value = json::from_str(&route(state, &["list", "--json"])?)?;
    let row = listed
        .get("routes")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .ok_or("the one route")?;
    let field = |name: &str| row.get(name).and_then(Value::as_u64).ok_or("a price field");
    Ok((
        field("price_version")?,
        field("price_input_micros")?,
        field("price_output_micros")?,
    ))
}

/// Whether `fault` is the refusal `why` names.
fn is(fault: PriceFault, why: Why) -> bool {
    match why {
        Why::Malformed => matches!(fault, PriceFault::Malformed),
        Why::TooPrecise => matches!(fault, PriceFault::TooPrecise),
        Why::TooLarge => matches!(fault, PriceFault::TooLarge),
    }
}

/// One piece of a rate, drawn from `of`.
fn pick(rng: &mut Seeded, of: &[&'static str]) -> Result<&'static str, Box<dyn Error>> {
    let at = usize::try_from(rng.below(u64::try_from(of.len())?)?)?;
    Ok(*of.get(at).ok_or("a piece")?)
}

/// A rate as a person types it: half the draws are hostile pieces glued together, half are a rate
/// meant (digits, usually a dot) with the white space a paste adds.
fn drawn(rng: &mut Seeded) -> Result<String, Box<dyn Error>> {
    if rng.below(2)? == 0 {
        return Ok(format!(
            "{}{}{}{}{}",
            pick(rng, &WRAPS)?,
            pick(rng, &WHOLES)?,
            pick(rng, &MARKS)?,
            pick(rng, &FRACTIONS)?,
            pick(rng, &WRAPS)?
        ));
    }
    let dotted = rng.below(3)? != 0;
    let (dot, tail) = if dotted {
        (".", pick(rng, &MEANT_FRACTIONS)?)
    } else {
        ("", "")
    };
    Ok(format!(
        "{}{}{dot}{tail}{}",
        pick(rng, &MEANT_WRAPS)?,
        pick(rng, &MEANT_WHOLES)?,
        pick(rng, &MEANT_WRAPS)?
    ))
}

/// The table as `list` last showed it: the revision and both rates.
type Table = (u64, u64, u64);

/// Prices `flash` at `text` on one flag and a plain rate on the other, and checks the door
/// against the grammar: stored as said with the revision one higher, or refused for the one fault
/// the grammar names against the flag that carried it with the table as it was. Whether the rate
/// was stored is the answer.
fn priced(
    state: &Path,
    draw: u32,
    text: &str,
    flag_in: bool,
    table: &mut Table,
) -> Result<bool, Box<dyn Error>> {
    let (input, output) = if flag_in { (text, "1") } else { ("1", text) };
    let flag = if flag_in { "--in" } else { "--out" };
    let said = route(state, &["price", "flash", "--in", input, "--out", output]);
    match (reference(text), said) {
        (Ok(micro), Ok(printed)) => {
            let value: Value = json::from_str(&printed)?;
            let (mine, other) = if flag_in {
                (micro, MICRO)
            } else {
                (MICRO, micro)
            };
            let revision = table.0.saturating_add(1);
            let field = |name: &str| value.get(name).and_then(Value::as_u64);
            assert_eq!(
                field("price_version"),
                Some(revision),
                "draw {draw}: {text:?}"
            );
            assert_eq!(
                field("price_input_micros"),
                Some(mine),
                "draw {draw}: {text:?} in"
            );
            assert_eq!(
                field("price_output_micros"),
                Some(other),
                "draw {draw}: {text:?} out"
            );
            *table = (revision, mine, other);
            assert_eq!(
                held(state)?,
                *table,
                "draw {draw}: {text:?} did not round trip"
            );
            Ok(true)
        }
        (Err(why), Err(RouteCliError::Price { flag: named, fault })) => {
            assert_eq!(named, flag, "draw {draw}: {text:?} named the wrong flag");
            assert!(
                is(fault, why),
                "draw {draw}: {text:?} is {why:?}, said {fault:?}"
            );
            assert_eq!(
                held(state)?,
                *table,
                "draw {draw}: a refusal of {text:?} changed the table"
            );
            Ok(false)
        }
        (want, got) => {
            Err(format!("draw {draw}: {text:?} should be {want:?}, the door said {got:?}").into())
        }
    }
}

/// Four hundred rates a person might paste, type or have a password manager fill, each priced on
/// a route that already holds a table: a rate the grammar admits is stored as exactly the
/// micro-dollars it says, in both columns, with the revision one higher and `list` agreeing; any
/// other is refused as exactly the one fault the grammar names, against the flag that carried
/// it, with the revision and both rates as they were. Bug caught: a rate read with a carry, a
/// fullwidth digit, a trailing dot or a seventh fraction digit stores a number nobody typed.
#[test]
fn sim_a_rate_is_stored_as_exactly_what_it_says_or_refused_for_one_reason() -> TestResult {
    let state = stocked()?;
    let mut rng = Seeded::from_seed(0x0903_0204);
    let mut table = held(state.path())?;
    let (mut accepted, mut refused) = (0_u32, 0_u32);
    for draw in 0..400_u32 {
        let text = drawn(&mut rng)?;
        let flag_in = rng.below(2)? == 0;
        if priced(state.path(), draw, &text, flag_in, &mut table)? {
            accepted = accepted.saturating_add(1);
        } else {
            refused = refused.saturating_add(1);
        }
    }
    assert!(
        accepted >= 20 && refused >= 100,
        "the draws reach both answers: {accepted} accepted, {refused} refused"
    );
    Ok(())
}

/// An agent that retries every answer runs thirty-two copies of `route price` on one route at
/// once, each with its own pair of rates. Every copy that is told it priced the route moved the
/// revision by exactly one (no price lost, none counted twice), the rates left are the pair of one
/// copy that was told it won and never one rate of each, and a copy that is refused says so in the
/// words of the store, not in a panic. Bug caught: a read, a bump and a write with no lock between
/// them lose a price or tear a pair.
#[test]
fn sim_copies_pricing_one_route_at_once_lose_no_price_and_tear_no_pair() -> TestResult {
    const COPIES: u64 = 32;
    let state = stocked()?;
    let start = held(state.path())?;
    let told: Vec<(u64, bool)> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for copy in 0..COPIES {
            let dir = state.path();
            handles.push(scope.spawn(move || {
                let input = format!("{}.5", copy.saturating_add(2));
                let output = format!("{}.25", copy.saturating_add(100));
                let said = route(dir, &["price", "flash", "--in", &input, "--out", &output]);
                (copy, said.is_ok())
            }));
        }
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .map_err(|cause| format!("a copy panicked: {cause:?}"))
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    let won: Vec<u64> = told.iter().filter(|one| one.1).map(|one| one.0).collect();
    let (version, input, output) = held(state.path())?;
    let moved = u64::try_from(won.len())?;
    assert_eq!(
        version,
        start.0.saturating_add(moved),
        "{moved} copies won; the revision says otherwise"
    );
    assert!(moved >= 1, "at least one copy prices the route");
    assert!(
        won.iter().any(|copy| {
            input
                == copy
                    .saturating_add(2)
                    .saturating_mul(MICRO)
                    .saturating_add(500_000)
                && output
                    == copy
                        .saturating_add(100)
                        .saturating_mul(MICRO)
                        .saturating_add(250_000)
        }),
        "the rates {input}/{output} are no winning copy's pair: a torn write"
    );
    Ok(())
}

/// Both rates wrong names the first, and either wrong rate refuses before the route is looked up
/// or the store is opened: a person pricing a route that does not exist with a rate that is not
/// a number is told about the number, and a state directory that never existed is still not made.
#[test]
fn a_refused_rate_is_told_before_the_route_is_looked_up_and_makes_no_store() -> TestResult {
    let parent = TempDir::new()?;
    let state = parent.join("never-made");
    let cases: [([&str; 6], &str, PriceFault); 4] = [
        (
            ["price", "nope", "--in", "abc", "--out", "1.2.3"],
            "--in",
            PriceFault::Malformed,
        ),
        (
            ["price", "nope", "--in", "1", "--out", "1.2.3"],
            "--out",
            PriceFault::Malformed,
        ),
        (
            [
                "price",
                "nope",
                "--in",
                "0.1234567",
                "--out",
                "99999999999999999999",
            ],
            "--in",
            PriceFault::TooPrecise,
        ),
        (
            ["price", "nope", "--in", "10000.000001", "--out", "x"],
            "--in",
            PriceFault::TooLarge,
        ),
    ];
    for (args, flag, why) in cases {
        let refused = route(&state, &args);
        assert!(
            matches!(refused, Err(RouteCliError::Price { flag: named, fault }) if named == flag && fault == why),
            "{args:?}: {refused:?}"
        );
        assert!(
            !state.exists(),
            "{args:?}: a refused rate made the state directory"
        );
    }
    Ok(())
}
