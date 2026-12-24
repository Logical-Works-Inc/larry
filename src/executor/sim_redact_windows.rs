//! Seeded simulations of a Windows directory in text (larry#962), run on every host. Requirement:
//! a hidden directory is found whatever its letter case, its separators, their JSON escape and its
//! verbatim prefix, and a longer name beside it is kept. The spellings are drawn here, never taken
//! from the code under test.

use std::path::Path;

use lgwks_std::seeded::Seeded;

use super::super::{PathStyle, Redactor};
use super::WindowsPath;
use crate::sim_error::SimError;

/// Seeds each simulation draws.
const SEEDS: u64 = 512;

/// `names` under `head` as one drawn spelling: separators, letter case and verbatim prefix.
fn spelled(rng: &mut Seeded, share: bool, names: &[&str]) -> Result<String, SimError> {
    // A slash, a backslash, and a backslash JSON escaped once and twice.
    let kinds = ["/", "\\", "\\\\", "\\\\\\\\"];
    let sep = *kinds
        .get(rng.index(kinds.len())?)
        .ok_or(SimError::Missing("a separator"))?;
    let mut text = match (rng.below(2)? == 0, share) {
        (true, true) => format!("{sep}{sep}?{sep}UNC{sep}"),
        (true, false) => format!("{sep}{sep}?{sep}"),
        (false, true) => sep.repeat(2),
        (false, false) => String::new(),
    };
    for (place, name) in names.iter().enumerate() {
        if place > 0 {
            text.push_str(sep);
        }
        for letter in name.chars() {
            if rng.below(2)? == 0 {
                text.extend(letter.to_uppercase());
            } else {
                text.extend(letter.to_lowercase());
            }
        }
    }
    Ok(text)
}

/// Every spelling of a drive's and a share's directory takes its name, wherever it stands and in
/// whichever spelling it was hidden, and what follows it is kept as it was written.
#[test]
fn sim_every_spelling_of_a_directory_is_hidden() -> Result<(), SimError> {
    let drive = ["C:", "Users", "Jörg"];
    let share = ["files", "home", "al.k"];
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let on_share = rng.below(2)? == 0;
        let names = if on_share { &share } else { &drive };
        let mut given = spelled(&mut rng, on_share, names)?;
        // A trailing separator, or two, is no part of the name.
        given.push_str(
            ["", "\\", "/", "\\\\"]
                .get(rng.index(4)?)
                .copied()
                .unwrap_or(""),
        );
        let mut redactor = Redactor::default();
        redactor.hide_as(PathStyle::Windows, Path::new(&given), "~");
        let written = spelled(&mut rng, on_share, names)?;
        for (before, after) in [
            ("", ""),
            ("open ", "\\src\\main.rs: no such file"),
            ("{\"cwd\":\"", "\"}"),
            ("a=", ";b=1\n"),
        ] {
            let text = format!("{before}{written}{after}");
            assert_eq!(
                redactor.observed(&text),
                format!("{before}~{after}"),
                "seed {seed}: {text:?} with {given:?} hidden"
            );
        }
    }
    Ok(())
}

/// A name that merely starts like the hidden one, another drive and half a path are kept, byte
/// for byte.
#[test]
fn sim_a_longer_name_or_another_drive_is_kept() -> Result<(), SimError> {
    let mut redactor = Redactor::default();
    redactor.hide_as(PathStyle::Windows, Path::new(r"C:\Users\al"), "~");
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let hidden = spelled(&mut rng, false, &["C:", "Users", "al"])?;
        let longer = ["ice", "_b", "-b", "9", "é"]
            .get(rng.index(5)?)
            .copied()
            .ok_or(SimError::Missing("an ending"))?;
        for kept in [
            format!("{hidden}{longer} is another"),
            spelled(&mut rng, false, &["D:", "Users", "al"])?,
            spelled(&mut rng, false, &["C:", "Users"])?,
            spelled(&mut rng, false, &["C:", "Users", "bo", "al"])?,
        ] {
            assert_eq!(redactor.observed(&kept), kept, "seed {seed}");
        }
    }
    Ok(())
}

/// The state directory inside the home takes its own name, however each was spelled and in
/// whichever order they were hidden: the verbatim prefix the system resolves one to never makes
/// the home the longer.
#[test]
fn sim_the_inner_directory_is_named_first() -> Result<(), SimError> {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let home = spelled(&mut rng, false, &["C:", "Users", "al"])?;
        let state = spelled(&mut rng, false, &["C:", "Users", "al", "st"])?;
        let mut both = [(home.as_str(), "~"), (state.as_str(), "<state>")];
        if rng.below(2)? == 0 {
            both.reverse();
        }
        let mut redactor = Redactor::default();
        for (path, name) in both {
            redactor.hide_as(PathStyle::Windows, Path::new(path), name);
        }
        assert_eq!(
            redactor.observed(&format!("{state}\\ws and {home}\\notes")),
            "<state>\\ws and ~\\notes",
            "seed {seed}"
        );
    }
    Ok(())
}

/// A drive, a share and a root are no directory of their own, so none hides anything; a directory
/// right beneath one does.
#[test]
fn a_root_hides_nothing() {
    for root in [
        "",
        "/",
        "\\",
        ".",
        "C:",
        "C:\\",
        "c:/",
        r"\\?\C:\",
        r"\\files\home",
        r"\\?\UNC\files\home\",
    ] {
        assert_eq!(WindowsPath::parse(root), None, "{root:?}");
    }
    for own in [
        r"C:\st",
        r"\\files\home\al",
        r"\\?\UNC\files\home\al",
        "/st",
    ] {
        assert!(WindowsPath::parse(own).is_some(), "{own:?}");
    }
    let mut redactor = Redactor::default();
    redactor.hide_as(PathStyle::Windows, Path::new("/st"), "<state>");
    assert_eq!(redactor.observed("at /ST/ws"), "at <state>/ws");
}

/// A Unix host spells a path one way: a backslash and letter case are part of its name, as they
/// were before Windows was a target.
#[cfg(unix)]
#[test]
fn a_unix_path_keeps_its_one_spelling() {
    let mut redactor = Redactor::default();
    redactor.hide(Path::new("/srv/Al\\"), "~");
    assert_eq!(
        redactor.observed("/srv/Al\\/x /srv/al\\/x /srv/Al/x"),
        "~/x /srv/al\\/x /srv/Al/x"
    );
}
