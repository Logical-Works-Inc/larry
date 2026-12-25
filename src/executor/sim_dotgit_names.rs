//! The names the `.git` guards are held to (larry#1071, ADR 0271): the families that open `.git`
//! without being spelled so, and their nearest harmless neighbours. A guard's own simulation
//! draws from them on every platform; `sim_dotgit.rs` holds them to git itself.

use lgwks_std::seeded::Seeded;

use crate::sim_error::SimError;

/// Families [`disguise`] draws from: HFS+ ignored code points, the 8.3 name, trailing spaces
/// and dots, a stream suffix, and a backslash.
pub(crate) const FAMILIES: u64 = 5;

/// The code points HFS+ ignores.
pub(super) const IGNORED: [char; 16] = [
    '\u{200c}', '\u{200d}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
    '\u{202e}', '\u{206a}', '\u{206b}', '\u{206c}', '\u{206d}', '\u{206e}', '\u{206f}', '\u{feff}',
];

/// Names one step away from one that opens `.git`, each an ordinary file to git.
pub(crate) const HARMLESS: [&str; 19] = [
    ".gitignore",
    ".gitattributes",
    ".github",
    ".gitkeep",
    ".git-x",
    ".git~1",
    ".git x",
    "x.git",
    "git",
    " .git",
    "..git",
    "git~10",
    "git~2",
    "git~2x",
    "git~1x",
    ".g\u{200b}it",
    "git\u{200c}~1",
    "a:.git",
    "a\\.github",
];

/// One entry of `table`.
pub(super) fn pick<T: Copy>(rng: &mut Seeded, table: &[T]) -> Result<T, SimError> {
    let at = rng.index(table.len())?;
    table
        .get(at)
        .copied()
        .ok_or(SimError::Missing("table entry"))
}

/// `name` with each letter in a drawn case.
pub(super) fn cased(rng: &mut Seeded, name: &str) -> Result<String, SimError> {
    let mut out = String::new();
    for letter in name.chars() {
        out.push(if rng.below(2)? == 0 {
            letter.to_ascii_uppercase()
        } else {
            letter
        });
    }
    Ok(out)
}

/// Between `least` and four spaces and dots.
fn trailing(rng: &mut Seeded, least: u64) -> Result<String, SimError> {
    let mut out = String::new();
    for _ in 0..rng
        .below(5_u64.saturating_sub(least))?
        .saturating_add(least)
    {
        out.push(pick(rng, &[' ', '.'])?);
    }
    Ok(out)
}

/// A name of `family` that opens `.git` on some file system and is not spelled `.git`.
pub(crate) fn disguise(rng: &mut Seeded, family: u64) -> Result<String, SimError> {
    let git = cased(rng, ".git")?;
    let short = cased(rng, "git~1")?;
    Ok(match family {
        0 => {
            let sure = rng.index(5)?;
            let mut name = String::new();
            for (at, letter) in git.chars().map(Some).chain([None]).enumerate() {
                let marks = rng.below(2)?.saturating_add(u64::from(at == sure));
                for _ in 0..marks {
                    name.push(pick(rng, &IGNORED)?);
                }
                name.extend(letter);
            }
            name
        }
        1 => format!("{short}{}", trailing(rng, 0)?),
        2 => format!("{git}{}", trailing(rng, 1)?),
        3 => format!(
            "{}{}:{}",
            pick(rng, &[git.as_str(), short.as_str()])?,
            trailing(rng, 0)?,
            pick(rng, &["", ":$INDEX_ALLOCATION", "x"])?
        ),
        _ => {
            let inner = rng.below(4)?;
            let name = disguise(rng, inner)?;
            format!(
                "{}{}{}",
                pick(rng, &["", "a\\", "a\\b\\"])?,
                pick(rng, &[git.as_str(), name.as_str()])?,
                pick(rng, &["\\", "\\hooks"])?
            )
        }
    })
}
