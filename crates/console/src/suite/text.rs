//! The log and the report against a plain model of a page of text.

use std::string::String;
use std::vec::Vec;

use proptest::prelude::*;

use super::{COLOURS, Memory, mode};
use crate::early::Early;
use crate::font;
use crate::log::Log;
use crate::paint::{Colours, Painter};
use crate::report::{MORE, Report};
use crate::screen::Rgb;

const RED: Colours = Colours {
    text: Rgb(255, 255, 255),
    background: Rgb(0x7a, 0x10, 0x20),
};

/// Every line `text` makes on a page `columns` wide that never ends, without
/// the spaces at their ends.
fn lines(text: &str, columns: usize) -> Vec<String> {
    let mut all: Vec<Vec<char>> = std::vec![Vec::new()];
    let mut column = 0;
    for c in text.chars() {
        match c {
            '\n' => {
                all.push(Vec::new());
                column = 0;
            }
            '\r' => column = 0,
            '\t' => column = columns.min(column - column % 8 + 8),
            c => {
                if column == columns {
                    all.push(Vec::new());
                    column = 0;
                }
                let line = all.last_mut().unwrap();
                while line.len() <= column {
                    line.push(' ');
                }
                line[column] = if (' '..='~').contains(&c) {
                    c
                } else {
                    '\u{fffd}'
                };
                column += 1;
            }
        }
    }
    all.into_iter()
        .map(|l| String::from(l.into_iter().collect::<String>().trim_end_matches(' ')))
        .collect()
}

/// The end of the lines, as the log shows it: each time there is no row left
/// it goes up by a quarter of them. The last line only takes a row once
/// something is on it (or a line follows it).
fn scrolled(text: &str, columns: usize, rows: usize) -> Vec<String> {
    let mut all = lines(text, columns);
    if text.ends_with(['\n', '\r', '\t']) && !anything_on_last_line(text) {
        all.pop();
    }
    let mut from = 0;
    while all.len() - from > rows {
        from += rows / 4;
    }
    let mut page = all.split_off(from);
    page.resize(rows, String::new());
    page
}

fn anything_on_last_line(text: &str) -> bool {
    text.rsplit('\n')
        .next()
        .unwrap()
        .contains(|c| c != '\r' && c != '\t')
}

fn log_on(width: u64, height: u64, bits: u16) -> (Memory, Painter, Log) {
    let mut m = Memory::new(&mode(width, height, bits));
    let p = Painter::new(m.screen, COLOURS);
    p.clear(&mut m);
    m.written = 0;
    (m, p, Log::new(p).unwrap())
}

#[test]
fn a_boot_log() {
    let (mut m, p, mut log) = log_on(640, 480, 32);
    log.push("Optimal kernel 0.0.1\ncpu:\tNX on\n");
    assert_eq!(m.written, 0, "push draws nothing");
    while log.step(&mut m) {}
    let page = m.read(&p, COLOURS);
    assert_eq!(page[0], "Optimal kernel 0.0.1");
    assert_eq!(page[1], "cpu:    NX on");
    assert!(page[2..].iter().all(|l| l.is_empty()));
    m.check_all_drawn();
}

#[test]
fn it_scrolls_only_when_there_is_something_new() {
    let (mut m, p, mut log) = log_on(320, 200, 16);
    assert_eq!((p.columns(), p.rows()), (40, 12));
    for n in 1..=12 {
        log.push(&std::format!("line {n}\n"));
    }
    while log.step(&mut m) {}
    // The new line after line 12 has not cost line 1 its place.
    assert_eq!(m.read(&p, COLOURS)[0], "line 1");
    assert_eq!(m.read(&p, COLOURS)[11], "line 12");
    // Now it goes up by a quarter of the 12 rows.
    log.push("x");
    while log.step(&mut m) {}
    assert_eq!(m.read(&p, COLOURS)[0], "line 4");
    assert_eq!(m.read(&p, COLOURS)[8..], ["line 12", "x", "", ""]);
    // Three more fit: two empty ones and y.
    log.push("\n\ny");
    while log.step(&mut m) {}
    assert_eq!(m.read(&p, COLOURS)[8..], ["line 12", "x", "", "y"]);
    log.push("\n\nz");
    while log.step(&mut m) {}
    assert_eq!(
        m.read(&p, COLOURS)[5..],
        ["line 12", "x", "", "y", "", "z", ""]
    );
}

#[test]
fn long_lines_go_on_in_the_next_row() {
    let (mut m, p, mut log) = log_on(320, 200, 32);
    let forty = "0123456789".repeat(4);
    // Exactly full, then a new line: no empty row between.
    log.push(&forty);
    log.push("\nab\n");
    log.push(&forty);
    log.push("cd");
    while log.step(&mut m) {}
    assert_eq!(
        m.read(&p, COLOURS)[..5],
        [&forty[..], "ab", &forty, "cd", ""]
    );
}

/// On screens where glyphs are twice and three times as big, with pixels left
/// over at the edges.
#[test]
fn big_glyphs() {
    for (width, height, bits, scale) in [(1613, 1450, 24, 2), (2400, 2163, 32, 3)] {
        let (mut m, p, mut log) = log_on(width, height, bits);
        assert_eq!(p.scale(), scale);
        log.push("Optimal kernel\n\n0123456789 @#%& xyz");
        while log.step(&mut m) {}
        let page = m.read(&p, COLOURS);
        assert_eq!(page[..3], ["Optimal kernel", "", "0123456789 @#%& xyz"]);
        m.check_all_drawn();
    }
}

#[test]
fn a_row_can_be_asked_for() {
    let (_, _, mut log) = log_on(320, 200, 32);
    log.push("one\ntwo!");
    let glyphs =
        |text: &str| -> Vec<u8> { std::format!("{text:40}").chars().map(font::glyph).collect() };
    assert_eq!(log.row(0), glyphs("one"));
    assert_eq!(log.row(1), glyphs("two!"));
    assert_eq!(log.row(11), glyphs(""));
}

#[test]
fn escape_sequences_are_only_text() {
    let (mut m, p, mut log) = log_on(320, 200, 32);
    log.push("a\x1b[2J\x08\x7fé");
    while log.step(&mut m) {}
    assert_eq!(
        m.read(&p, COLOURS)[0],
        "a\u{fffd}[2J\u{fffd}\u{fffd}\u{fffd}"
    );
}

#[test]
fn only_what_changed_is_drawn() {
    let (mut m, _, mut log) = log_on(640, 480, 32);
    const CELL: usize = 8 * 16 * 4;
    log.push("warning: abc");
    assert!(log.step(&mut m));
    assert_eq!(m.written, 12 * CELL);
    assert!(!log.step(&mut m));
    // The same again is nothing; one letter is one cell.
    log.push("\rwarning: abc");
    assert!(!log.step(&mut m));
    log.push("\rwarning: aXc");
    assert!(log.step(&mut m));
    assert_eq!(m.written, 13 * CELL);
    // Rows apart: each is a step, and the empty one between is none.
    log.push("\n\nx\ny");
    assert!(log.step(&mut m) && log.step(&mut m));
    assert!(!log.step(&mut m));
    assert_eq!(m.written, 15 * CELL);
}

#[test]
fn a_report_covers_the_log_and_leaves_its_end() {
    let (mut m, p, mut log) = log_on(320, 200, 32);
    for n in 1..=12 {
        log.push(&std::format!("line {n}\n"));
    }
    while log.step(&mut m) {}
    let red = Painter::new(m.screen, RED);
    let mut report = Report::new(red);
    report.write(&mut m, "KERNEL PANIC\n\nrip\t0x10");
    let (in_red, in_blue) = (m.read(&red, RED), m.read(&p, COLOURS));
    assert_eq!(in_red[..3], ["KERNEL PANIC", "", "rip     0x10"]);
    assert_eq!(in_blue[3..5], ["line 4", "line 5"]);
    assert_eq!(in_blue[11], "line 12");
    m.check_all_drawn();
}

#[test]
fn a_report_that_is_too_long_keeps_its_start() {
    let (mut m, _, _) = log_on(320, 200, 32);
    let red = Painter::new(m.screen, RED);
    let mut report = Report::new(red);
    for n in 1..=12 {
        report.write(&mut m, &std::format!("line {n}\n"));
    }
    assert_eq!(m.read(&red, RED)[11], "line 12", "it just fits");
    report.write(&mut m, "13");
    let page = m.read(&red, RED);
    assert_eq!(page[0], "line 1");
    assert_eq!(page[10], "line 11");
    assert_eq!(page[11], MORE);
    let before = m.written;
    report.write(&mut m, "\nline 14\n");
    assert_eq!(m.written, before);
}

#[test]
fn early_text_is_kept_up_to_its_room() {
    let mut e = Early::<8>::default();
    e.push("abc");
    e.push("de");
    assert_eq!((e.text(), e.lost()), ("abcde", 0));
    // é is 2 bytes and does not fit in the 1 that is left after "fg"; the
    // "h" would, but there would be a gap.
    e.push("fgé");
    assert_eq!((e.text(), e.lost()), ("abcdefg", 2));
    e.push("h");
    assert_eq!((e.text(), e.lost()), ("abcdefg", 3));
    let mut full = Early::<3>::new();
    full.push("abc");
    assert_eq!((full.text(), full.lost()), ("abc", 0));
}

fn words() -> impl Strategy<Value = Vec<String>> {
    // Short pieces, line ends and tabs, and now and then one over 40 long.
    let piece = prop_oneof![
        4 => "[ -~]{0,20}",
        3 => Just(String::from("\n")),
        1 => Just(String::from("\t")),
        1 => Just(String::from("\r")),
        1 => "[a-zé\x1b]{35,95}",
    ];
    proptest::collection::vec(piece, 0..60)
}

proptest! {
    /// Drawn in full, or a few rows at a time between the pushes, the screen
    /// ends up showing the end of the text.
    #[test]
    fn the_log_shows_the_end_of_its_text(
        words in words(),
        steps in proptest::collection::vec(0..4usize, 60),
        bits in prop_oneof![Just(15), Just(16), Just(24), Just(32)],
        (width, height) in (320..400u64, 200..250u64),
    ) {
        let (mut m, p, mut log) = log_on(width, height, bits);
        let mut text = String::new();
        for (word, n) in words.iter().zip(steps) {
            log.push(word);
            text.push_str(word);
            for _ in 0..n {
                log.step(&mut m);
            }
        }
        while log.step(&mut m) {}
        prop_assert_eq!(m.read(&p, COLOURS), scrolled(&text, p.columns(), p.rows()));
        m.check_all_drawn();
    }

    /// The report shows the start of its text, the same however it is cut up.
    #[test]
    fn the_report_shows_the_start_of_its_text(words in words(), height in 200..500u64) {
        let (mut m, _, _) = log_on(330, height, 32);
        let red = Painter::new(m.screen, RED);
        let mut report = Report::new(red);
        let mut text = String::new();
        for word in &words {
            report.write(&mut m, word);
            text.push_str(word);
        }
        let mut all = lines(&text, red.columns());
        if !anything_on_last_line(&text) {
            all.pop();
        }
        let page = m.read(&red, RED);
        let rows = red.rows();
        if all.len() > rows {
            prop_assert_eq!(&page[..rows - 1], &all[..rows - 1]);
            prop_assert_eq!(&page[rows - 1], MORE);
        } else {
            prop_assert_eq!(&page[..all.len()], &all[..]);
        }
    }
}
