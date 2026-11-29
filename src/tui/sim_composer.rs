//! Seeded simulations of the composer's rows and cursor against a reference wrap and the
//! painted grid (larry#799, ADR 0216).
//!
//! Source: GNU Readline's redisplay, where the cursor sits on the character it precedes, and
//! UAX #11, which gives a combining mark no cell of its own.
//! Requirement: at every width the composer's rows hold the text in order, the cursor is on the
//! cell its character is drawn in (a character that wraps, a newline after a full row and a
//! combining mark included), and the cursor never leaves the box.

use super::{Draw, Model, SEEDS, edit};
use crate::tui::buffer::Buffer;
use crate::tui::composer::{Composer, MAX_ROWS};
use crate::tui::style::char_width;

/// What the person types: one and two cell characters, combining marks with and without a
/// character before them, spaces, newlines and long runs.
const PIECES: [&str; 12] = [
    "a",
    "bc",
    " ",
    "\n",
    "é",
    "表",
    "表示",
    "e\u{301}",
    "\u{301}",
    "a\u{300}\u{302}",
    "abcdefghijklmnopqrstuvwxyz0123456789",
    "表表表表表表表表表表表表表表表表",
];
/// The widest frame drawn; every width from one to it runs.
const WIDEST: usize = 200;

/// The rows and the cursor `model` must draw as in a box `width` cells wide.
fn reference(model: &Model, width: usize) -> (Vec<String>, (usize, usize)) {
    let room = width.saturating_sub(2).max(1);
    let mut rows = vec![String::new()];
    let mut used = 0_usize;
    // The column of the row's last character that has a cell.
    let mut base = 0_usize;
    let mut cursor = (0_usize, 0_usize);
    for (at, &character) in model.chars.iter().enumerate() {
        let newline = character == '\n';
        let here = at == model.cursor;
        let cells = if newline {
            usize::from(here)
        } else {
            char_width(character)
        };
        if cells > 0 && used.saturating_add(cells) > room {
            rows.push(String::new());
            used = 0;
            base = 0;
        }
        if here {
            let column = if cells == 0 { base } else { used };
            cursor = (column, rows.len().saturating_sub(1));
        }
        if newline {
            rows.push(String::new());
            used = 0;
            base = 0;
        } else {
            if cells > 0 {
                base = used;
            }
            used = used.saturating_add(cells);
            if let Some(row) = rows.last_mut() {
                row.push(character);
            }
        }
    }
    if model.cursor == model.chars.len() {
        if used >= room {
            rows.push(String::new());
            used = 0;
        }
        cursor = (used, rows.len().saturating_sub(1));
    }
    let skip = cursor.1.saturating_add(1).saturating_sub(MAX_ROWS);
    let shown = rows
        .iter()
        .enumerate()
        .skip(skip)
        .take(MAX_ROWS)
        .map(|(index, row)| {
            let lead = if index == 0 { "› " } else { "  " };
            let body = if model.chars.is_empty() {
                "ask"
            } else {
                row.as_str()
            };
            format!("{lead}{body}")
        })
        .collect();
    let column = cursor.0.saturating_add(2).min(width.saturating_sub(1));
    (shown, (column, cursor.1.saturating_sub(skip)))
}

/// The cell at `column` of a painted `row`: its character and the marks joined to it, or
/// nothing when no character starts there.
fn cell_at(row: &str, column: usize) -> String {
    let mut next = 0_usize;
    let mut cell = String::new();
    for character in row.chars() {
        let cells = char_width(character);
        if cells == 0 {
            if !cell.is_empty() {
                cell.push(character);
            }
            continue;
        }
        if !cell.is_empty() {
            break;
        }
        if next == column {
            cell.push(character);
        }
        next = next.saturating_add(cells);
    }
    cell
}

/// What the cursor's cell must start with and hold, for a box with room for `room` cells of
/// text: `None` when the character under the cursor has no cell on this screen.
fn under(model: &Model, room: usize) -> Option<(char, Option<char>)> {
    if model.chars.is_empty() {
        return Some(('a', None));
    }
    let character = match model.chars.get(model.cursor) {
        None | Some(&'\n') => return Some((' ', None)),
        Some(&character) => character,
    };
    if char_width(character) > 0 {
        return (char_width(character) <= room).then_some((character, None));
    }
    // A mark is drawn in the cell of the character before it on its line.
    let head: &[char] = match model.chars.get(..model.cursor) {
        Some(head) => head,
        None => &[],
    };
    let base = head
        .iter()
        .rev()
        .take_while(|&&before| before != '\n')
        .find(|&&before| char_width(before) > 0)?;
    (char_width(*base) <= room).then_some((*base, Some(character)))
}

/// The editor at the keyboard: for every seed and every width from 1 to 200, typing, deleting
/// and moving through ASCII, two cell and combining text draws the reference rows, with the
/// cursor on the painted cell of its character and inside the box. Catches a cursor left past
/// the end of the row above, past the last column, or beside the cell of a combining mark.
#[test]
fn sim_composer_cursor_sits_on_its_character_for_every_seed() {
    let (mut wrapped, mut full, mut marked) = (0_usize, 0_usize, 0_usize);
    for seed in 0..SEEDS {
        let mut draw = Draw(seed);
        let mut composer = Composer::default();
        let mut model = Model::default();
        let widths = u64::try_from(WIDEST).into_iter().sum();
        let width = seed
            .checked_rem(widths)
            .and_then(|at| usize::try_from(at).ok())
            .into_iter()
            .sum::<usize>()
            .saturating_add(1);
        let room = width.saturating_sub(2).max(1);
        // A run that fills a row to its last cell, so wide screens wrap too.
        let fill = "x".repeat(room);
        for step in 0..96 {
            // Type, step left or right, jump to the line's end, or any readline key.
            let op = match draw.pick(8) {
                0..=2 => 0,
                3 | 4 => 3,
                5 => 4,
                6 => 6,
                _ => draw.pick(11),
            };
            let text = if draw.pick(6) == 0 {
                fill.as_str()
            } else {
                draw.word(&PIECES)
            };
            edit(&mut composer, op, text);
            model.apply(op, text);
            let (lines, cursor) = composer.render(width, "ask");
            let shown: Vec<String> = lines
                .iter()
                .map(|line| line.iter().map(|span| span.text.as_str()).collect())
                .collect();
            let at = format!("seed {seed} step {step} width {width}");
            assert_eq!((shown, cursor), reference(&model, width), "{at}");
            assert!(
                cursor.0 < width && cursor.1 < lines.len(),
                "outside the box at {cursor:?}: {at}"
            );
            // Under three cells the lead fills the box and no text is drawn.
            if width < 3 {
                continue;
            }
            let Some((base, mark)) = under(&model, room) else {
                continue;
            };
            let mut grid = Buffer::new(width, lines.len());
            for (y, line) in lines.iter().enumerate() {
                grid.put_line(0, y, width, line);
            }
            let cell = cell_at(&grid.row_text(cursor.1), cursor.0);
            assert!(
                cell.starts_with(base) && mark.is_none_or(|mark| cell.contains(mark)),
                "the cursor's cell holds {cell:?}, not {base:?} {mark:?}: {at}"
            );
            marked = marked.saturating_add(usize::from(mark.is_some()));
            let continued = cursor.0 == 2
                && model.cursor > 0
                && model.chars.get(model.cursor.saturating_sub(1)) != Some(&'\n');
            let newline = model.chars.get(model.cursor) == Some(&'\n');
            full = full.saturating_add(usize::from(continued && newline));
            wrapped = wrapped.saturating_add(usize::from(continued && base != ' '));
        }
    }
    // The seeds reach each case the rule names.
    assert!(
        wrapped > 0 && full > 0 && marked > 0,
        "wrapped {wrapped}, newline after a full row {full}, on a mark {marked}"
    );
}
