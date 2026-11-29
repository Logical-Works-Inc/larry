//! Seeded simulations of the slash popup and the history walk (larry#784).
//!
//! Source: GNU Readline 8.2, "Commands For Manipulating The History" (`previous-history` and
//! `next-history` walk every entered line) and its completion rule: a completed word is the
//! word typed in full. Requirement: Enter after a completed popup row does what the typed
//! command does, and Up and Down walk every history entry, slash commands included.

use lgwks_std::seeded::Seeded;

use crate::sim_error::SimError;
use crate::tui::app::{App, Input, Key};
use crate::tui::buffer::render;
use crate::tui::cells::Header;
use crate::tui::composer::{COMMANDS, Composer};

/// Seeds each simulation runs.
const SEEDS: u64 = 512;
/// The frame's columns.
const WIDTH: usize = 80;
/// The frame's rows.
const HEIGHT: usize = 34;
/// What a history entry is drawn from: slash words that open the popup and text that does not.
const ENTRIES: [&str; 10] = [
    "/",
    "/help",
    "/st",
    "/status",
    "/ps",
    "/re",
    "/quit",
    "fix the build",
    "ls",
    "a\nb",
];

/// A fresh frame.
fn app() -> App {
    let header = Header {
        version: String::from("0.0.0"),
        model: Ok(String::from("sim-model")),
        directory: String::from("~/sim"),
        blocked: None,
    };
    App::new(header, vec![String::from("model: sim")], WIDTH, HEIGHT)
}

/// The bytes a full paint of `app` writes.
fn painted(app: &App) -> Vec<u8> {
    let mut wire = Vec::new();
    render(None, &app.draw(), &mut wire);
    wire
}

/// fat-finger: for 512 seeds a prefix of a command, any number of Downs past its row, the
/// Ups back, Tab and Enter do exactly what the whole command and Enter do. Catches a popup
/// row left selected past the completed word, which turns `/stop` into an unknown command.
#[test]
fn sim_tui_enter_after_a_completed_popup_row_runs_that_command() -> Result<(), SimError> {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let name = COMMANDS
            .get(rng.index(COMMANDS.len())?)
            .ok_or(SimError::Missing("a command"))?
            .0;
        let typed = rng.index(name.len().saturating_sub(1))?.saturating_add(1);
        let prefix = name.get(..typed).ok_or(SimError::Missing("a prefix"))?;
        let rows: Vec<&str> = COMMANDS
            .iter()
            .map(|&(known, _)| known)
            .filter(|known| known.starts_with(prefix))
            .collect();
        let row = rows
            .iter()
            .position(|&known| known == name)
            .ok_or(SimError::Missing("the command's row"))?;
        let past = rng.index(4)?;

        let mut chosen = app();
        chosen.handle(Input::Paste(String::from(prefix)));
        let downs = row.saturating_add(past);
        for _ in 0..downs {
            chosen.handle(Input::Key(Key::Down));
        }
        let reached = downs.min(rows.len().saturating_sub(1));
        for _ in row..reached {
            chosen.handle(Input::Key(Key::Up));
        }
        chosen.handle(Input::Key(Key::Tab));
        let completed = chosen.handle(Input::Key(Key::Enter));

        let mut reference = app();
        reference.handle(Input::Paste(String::from(name)));
        let whole = reference.handle(Input::Key(Key::Enter));

        assert_eq!(completed, whole, "seed {seed}: {prefix} to {name}");
        assert_eq!(
            painted(&chosen),
            painted(&reference),
            "seed {seed}: {prefix} to {name}"
        );
    }
    Ok(())
}

/// operator: for 512 seeds of up to eleven entries, Up from an empty box shows every kept
/// entry newest first and Down shows them back to an empty box. Catches a recalled slash
/// command that opens the popup and takes the arrows away from the history.
#[test]
fn sim_tui_up_and_down_walk_history_through_slash_entries() -> Result<(), SimError> {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let mut composer = Composer::default();
        let mut model: Vec<&str> = Vec::new();
        for _ in 0..rng.below(12)? {
            let text = *ENTRIES
                .get(rng.index(ENTRIES.len())?)
                .ok_or(SimError::Missing("an entry"))?;
            composer.insert(text);
            composer.take();
            if model.last() != Some(&text) {
                model.push(text);
            }
        }

        for (back, expected) in model.iter().rev().enumerate() {
            // Up recalls only from the first line.
            if composer.text().contains('\n') {
                composer.home();
                composer.left();
                composer.home();
            }
            composer.up();
            assert_eq!(composer.text(), *expected, "seed {seed}: up {back}");
        }
        for expected in model.iter().skip(1) {
            composer.down();
            assert_eq!(composer.text(), *expected, "seed {seed}: down");
        }
        composer.down();
        assert_eq!(composer.text(), "", "seed {seed}: past the newest");
    }
    Ok(())
}
