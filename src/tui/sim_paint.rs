//! What a paint and a paste cost (larry#523, ADR 0166): a paint wraps only the entries it has
//! not wrapped for this width, and a paste is read and held only up to the composer's bound.
//! One seed drives every text, width and scroll. Sources: CWE-770 (allocation without limits)
//! and CWE-407 (inefficient algorithmic complexity). Requirement: the terminal stays quick
//! however long the transcript or the paste is.

use std::collections::VecDeque;

use crate::executor::MAX_INSTRUCTION_BYTES;
use crate::tui::app::{App, Input, Key, MAX_ENTRIES};
use crate::tui::buffer::Buffer;
use crate::tui::cells::{Entry, Header, wrap_count};
use crate::tui::layout::{SPLIT_MIN, split};
use crate::tui::rows::{KEPT_ROWS, Log};
use crate::tui::sim_tui::Seeded;
use crate::tui::style::{Line, Style, sanitize, sanitize_paste};

/// Words a seeded entry is made of: short, wider than a narrow column, and two-cell.
const WORDS: [&str; 6] = [
    "a",
    "retry",
    "boundary",
    "表示幅",
    "pneumonoultramicroscopicsilicovolcanoconiosis",
    "e\u{301}",
];

/// `lines` lines of one to four seeded words.
fn text(rng: &mut Seeded, lines: usize) -> String {
    let mut out = String::new();
    for line in 0..lines {
        if line > 0 {
            out.push('\n');
        }
        for word in 0..=rng.pick(4) {
            if word > 0 {
                out.push(' ');
            }
            out.push_str(rng.word(&WORDS));
        }
    }
    out
}

/// One seeded entry of up to `lines` lines.
fn entry(rng: &mut Seeded, lines: usize) -> Entry {
    let said = rng.pick(lines.saturating_add(1));
    let said = text(rng, said);
    match rng.pick(5) {
        0 => Entry::User(said),
        1 => Entry::Said(said),
        2 => Entry::Notice(Style::WARN, said),
        3 => Entry::Info(said.lines().map(str::to_owned).collect()),
        _ => Entry::ran(said.clone(), "exit 0", vec![said], true),
    }
}

/// Pages up until the view stops moving, so every entry has been on screen.
fn to_the_top(app: &mut App) {
    loop {
        let before = screen(app);
        app.handle(Input::Key(Key::PageUp));
        if screen(app) == before {
            return;
        }
    }
}

/// The transcript's rows when every entry is wrapped anew, a blank row between entries.
fn every_row(app: &App, width: usize) -> Vec<Line> {
    let mut rows = Vec::new();
    for (index, entry) in app.entries().iter().enumerate() {
        if index > 0 {
            rows.push(Vec::new());
        }
        rows.extend(entry.lines(width));
    }
    rows
}

/// A transcript of more than 10,000 rows is wrapped once: a repaint, a tick and a scroll wrap
/// nothing, one new entry wraps that entry alone, and a new width wraps only what it shows.
#[test]
fn sim_an_unchanged_draw_does_not_rewrap() {
    let mut rng = Seeded::new(523);
    let mut app = App::new(header(), Vec::new(), 100, 34);
    for _ in 0..120 {
        let said = text(&mut rng, 100);
        app.transcript().push(Entry::Said(said));
    }
    assert!(every_row(&app, 98).len() > 10_000);
    wrap_count::take();
    let shown = screen(&app);
    let (first, _) = wrap_count::take();
    assert!(
        first <= 2,
        "a first paint wraps only what it shows: {first}"
    );
    assert_eq!(screen(&app), shown);
    assert_eq!(
        wrap_count::take(),
        (0, 0),
        "an unchanged draw wraps nothing"
    );
    to_the_top(&mut app);
    let (climbed, _) = wrap_count::take();
    assert_eq!(climbed, app.entries().len().saturating_sub(first));
    for _ in 0..1_000 {
        app.handle(Input::Key(Key::PageDown));
    }
    assert_eq!(screen(&app), shown, "the bottom is the bottom again");
    app.handle(Input::Key(Key::PageUp));
    screen(&app);
    assert_eq!(wrap_count::take(), (0, 0), "scrolling wraps nothing twice");
    app.handle(Input::Key(Key::PageDown));
    app.transcript().push(Entry::Said(String::from("one more")));
    screen(&app);
    assert_eq!(
        wrap_count::take(),
        (1, 1),
        "only the changed row is wrapped"
    );
    app.handle(Input::Resize(60, 34));
    screen(&app);
    let (narrowed, _) = wrap_count::take();
    assert!(
        (1..=3).contains(&narrowed),
        "a new width wraps what it shows: {narrowed}"
    );
}

/// A transcript of 80,000 rows, far past the rows kept: every paint of a climb to the top and
/// back keeps at most the bound, and what was dropped paints the same again.
#[test]
fn sim_the_rows_kept_off_the_screen_are_bounded() {
    let mut app = App::new(header(), Vec::new(), 100, 34);
    for index in 0..80 {
        let said = vec![format!("row {index}"); 1_000].join("\n");
        app.transcript().push(Entry::Said(said));
    }
    let shown = screen(&app);
    let mut most = 0;
    for key in [Key::PageUp, Key::PageDown] {
        for _ in 0..6_000 {
            app.handle(Input::Key(key));
            app.draw();
            most = most.max(app.transcript().log().kept());
        }
        if key == Key::PageUp {
            let top = screen(&app);
            assert!(
                top.contains("sim-model"),
                "the climb reached the top: {top}"
            );
        }
    }
    // An entry here is 1,000 rows and only whole entries are dropped.
    assert!(
        (KEPT_ROWS - 1_000..=KEPT_ROWS).contains(&most),
        "the bound is reached and held: {most}"
    );
    assert_eq!(screen(&app), shown, "the bottom is the bottom again");
}

/// Where the rows from the bottom fill the screen exactly, the entry above them is not wrapped.
#[test]
fn sim_a_paint_wraps_no_entry_past_the_rows_it_shows() {
    // One-row entries with a blank between them fill an odd number of rows exactly; the
    // chat area is the screen less the rule, the box and the footer.
    for rows in (8..40).step_by(2) {
        let mut app = App::new(header(), Vec::new(), 80, rows);
        for _ in 0..40 {
            app.transcript().push(Entry::Said(String::from("x")));
        }
        wrap_count::take();
        app.draw();
        let shown = rows.saturating_sub(3).div_ceil(2);
        assert_eq!(
            wrap_count::take(),
            (shown, shown),
            "a screen of {rows} rows"
        );
    }
}

/// An entry of `rows` rows.
fn tall(rows: usize) -> Entry {
    Entry::Said(vec!["x"; rows].join("\n"))
}

/// Wraps every entry of `log` and paints its bottom ten rows, which bounds what is kept.
fn paint(log: &Log) {
    log.reach(80, usize::MAX);
    log.window(80, 0, 10, |_, _| {});
}

/// Rows that make exactly the bound are all kept; one row more drops the farthest entry.
#[test]
fn sim_rows_at_the_bound_are_all_kept() {
    // The bound is 32 entries of this size.
    let each = 1_024;
    let mut log = Log::from((0..32).map(|_| tall(each)).collect::<VecDeque<_>>());
    paint(&log);
    assert_eq!(log.kept(), KEPT_ROWS);
    log.push(tall(1), MAX_ENTRIES);
    paint(&log);
    assert_eq!(log.kept(), KEPT_ROWS - each + 1);
}

/// An entry on screen keeps its rows though they alone pass the bound, so a repaint of it
/// wraps nothing.
#[test]
fn sim_an_entry_on_screen_past_the_bound_keeps_its_rows() {
    let log = Log::from(VecDeque::from([tall(KEPT_ROWS + 1)]));
    paint(&log);
    assert_eq!(log.kept(), KEPT_ROWS + 1);
    wrap_count::take();
    paint(&log);
    assert_eq!(wrap_count::take(), (0, 0));
}

/// Rows are dropped from the end farthest from the screen first: at the middle of a long
/// transcript the entries next to the screen are still wrapped.
#[test]
fn sim_the_rows_beside_the_screen_are_dropped_last() {
    let log = Log::from((0..64).map(|_| tall(1_000)).collect::<VecDeque<_>>());
    log.reach(80, usize::MAX);
    // Each entry is its 1,000 rows and a blank one: this scroll stands in the middle, and
    // the paint there is the first to bound what is kept.
    let middle = 32 * 1_001;
    log.window(80, middle, 10, |_, _| {});
    wrap_count::take();
    for beside in [middle - 5_000, middle + 5_000] {
        log.window(80, beside, 10, |_, _| {});
        assert_eq!(wrap_count::take(), (0, 0), "{beside} rows up");
    }
}

/// A new width keeps no row of the old one: those can never be painted again.
#[test]
fn sim_a_new_width_keeps_no_row_of_the_old() {
    let mut app = App::new(header(), Vec::new(), 100, 34);
    for index in 0..40 {
        // Every row differs, so the climb stops only at the top.
        let said: Vec<String> = (0..200).map(|row| format!("row {index}.{row}")).collect();
        app.transcript().push(Entry::Said(said.join("\n")));
    }
    to_the_top(&mut app);
    assert!(app.transcript().log().kept() >= 8_000);
    for _ in 0..1_000 {
        app.handle(Input::Key(Key::PageDown));
    }
    app.handle(Input::Resize(60, 34));
    app.draw();
    let kept = app.transcript().log().kept();
    assert!(
        kept <= 400,
        "only what the new width wrapped is kept: {kept}"
    );
}

/// Whatever is pushed, scrolled or resized, past the transcript's bound too, the rows on screen
/// are the rows a wrap of the whole transcript would show.
#[test]
fn sim_the_kept_rows_paint_what_a_full_wrap_paints() {
    for seed in 0..48 {
        let mut rng = Seeded::new(seed);
        let (mut columns, mut rows) = (20 + rng.pick(80), 8 + rng.pick(30));
        let mut app = App::new(header(), Vec::new(), columns, rows);
        let mut scroll = 0_usize;
        if seed % 8 == 0 {
            for _ in 0..MAX_ENTRIES {
                app.transcript().push(Entry::Said(String::from("old")));
            }
        }
        for step in 0..80 {
            let page = rows.checked_div(2).into_iter().sum::<usize>().max(1);
            let width = split(columns, rows).chat.width.saturating_sub(2).max(1);
            match rng.pick(6) {
                0 => {
                    app.handle(Input::Key(Key::PageUp));
                    let total = every_row(&app, width).len();
                    scroll = scroll.saturating_add(page).min(total);
                }
                1 => {
                    app.handle(Input::Key(Key::PageDown));
                    scroll = scroll.saturating_sub(page);
                }
                2 => {
                    (columns, rows) = (20 + rng.pick(SPLIT_MIN - 21), 8 + rng.pick(30));
                    app.handle(Input::Resize(columns, rows));
                }
                _ => {
                    let pushed = entry(&mut rng, 12);
                    app.transcript().push(pushed);
                }
            }
            let width = split(columns, rows).chat.width.saturating_sub(2).max(1);
            // The bottom block of an idle, empty composer: the rule, the box and the footer.
            let area = rows.saturating_sub(3);
            let every = every_row(&app, width);
            let end = every.len() - scroll.min(every.len().saturating_sub(area));
            let mut expected = Buffer::new(columns, rows);
            for (offset, line) in every
                .get(end.saturating_sub(area)..end)
                .into_iter()
                .flatten()
                .enumerate()
            {
                expected.put_line(1, offset, columns.saturating_sub(1), line);
            }
            let frame = app.draw();
            for row in 0..area {
                assert_eq!(
                    frame.buffer.row_text(row),
                    expected.row_text(row),
                    "seed {seed} step {step} row {row} at {columns}x{rows}, scroll {scroll}"
                );
            }
        }
    }
}

/// A header for a simulated run.
fn header() -> Header {
    Header {
        version: String::from("0.0.0"),
        model: Ok(String::from("sim-model")),
        directory: String::from("~/sim"),
        blocked: None,
    }
}

/// Every row of the frame as one text.
fn screen(app: &App) -> String {
    let frame = app.draw();
    (0..frame.buffer.height())
        .map(|row| frame.buffer.row_text(row))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Pieces a seeded paste is made of: line ends of every kind, a tab, a character the sanitizer
/// drops and a three-byte one.
const PASTED: [&str; 8] = ["a", "boundary ", "\r", "\r\n", "\n", "\t", "\u{200b}", "表"];

/// Under the read bound a paste is kept exactly as one rewritten, sanitized and cut whole was.
#[test]
fn sim_a_paste_is_kept_as_if_sanitized_whole() {
    for seed in 0..500 {
        let mut rng = Seeded::new(seed);
        let paste: String = (0..rng.pick(300)).map(|_| rng.word(&PASTED)).collect();
        let room = rng.pick(600);
        let clean = sanitize(&paste.replace("\r\n", "\n").replace('\r', "\n"), true);
        let end = clean.floor_char_boundary(room);
        let (kept, whole) = sanitize_paste(&paste, room, usize::MAX);
        assert_eq!(
            (Some(kept.as_str()), whole),
            (clean.get(..end), end == clean.len()),
            "seed {seed}: {paste:?} into {room}"
        );
    }
}

/// A paste is read to the last byte of the read bound and no further: what starts one byte
/// before it is kept, what starts on it is not.
#[test]
fn sim_a_paste_is_read_to_its_bound() {
    let read = MAX_INSTRUCTION_BYTES.saturating_mul(2);
    for (dropped, kept) in [(read.saturating_sub(1), "x"), (read, "")] {
        let mut app = App::new(header(), Vec::new(), 120, 34);
        // Each control byte is one byte the sanitizer drops.
        let mut paste = "\u{1}".repeat(dropped);
        paste.push('x');
        app.handle(Input::Paste(paste));
        assert_eq!(app.composer.text(), kept, "{dropped} bytes before it");
    }
}

/// A paste of 64 MiB of tabs, which the old copy grew to 256 MiB, is held in no more than the
/// composer's bound.
#[test]
fn sim_a_huge_paste_is_held_at_the_bound() {
    let paste = "\t".repeat(64 << 20);
    let bound = MAX_INSTRUCTION_BYTES;
    let (kept, whole) = sanitize_paste(&paste, bound, bound.saturating_mul(2));
    assert_eq!((kept.len(), whole), (bound, false));
    assert!(kept.capacity() <= bound, "{} bytes held", kept.capacity());
}

/// A paste of more than twice the bound is not read past it: what stands there is not kept, and
/// the person is told the paste was cut.
#[test]
fn sim_paste_work_is_bounded_by_instruction_cap() {
    let mut app = App::new(header(), Vec::new(), 120, 34);
    // Each zero width space is three bytes the sanitizer drops, so the tail is past the bound.
    let mut paste = "\u{200b}".repeat(MAX_INSTRUCTION_BYTES);
    paste.push_str("tail-past-the-bound");
    app.handle(Input::Paste(paste));
    assert_eq!(
        app.composer.text(),
        "",
        "nothing past twice the bound is read"
    );
    let shown = screen(&app);
    assert!(
        shown.contains("The paste was cut"),
        "the person is told: {shown}"
    );
}
