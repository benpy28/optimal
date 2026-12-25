//! The font: read right, and every character told from the others.

use std::string::String;

use crate::font::{self, UNKNOWN, glyph, parse, rows};

/// A font file whose glyphs are all one pixel, but for `!`, which is `art`.
fn file(art: &str) -> String {
    let mut text = String::from("About it.\n\n= !\n") + art;
    for c in '"'..='~' {
        text += &std::format!("= {c}\n#\n");
    }
    text + "= mark\n#\n"
}

#[test]
fn a_drawing_can_fill_all_it_may() {
    // An empty line is no row.
    let art = "#######\n".repeat(6) + "\n" + &"#######\n".repeat(7);
    let glyphs = parse(file(&art).as_bytes());
    let mut full = [0x7f; 16];
    (full[0], full[1], full[15]) = (0, 0, 0);
    assert_eq!(glyphs[1], full);
    assert_eq!(glyphs[2][2], 0x40);
}

#[test]
#[should_panic(expected = "too many rows")]
fn a_drawing_with_a_row_too_many() {
    parse(file(&".\n".repeat(14)).as_bytes());
}

#[test]
#[should_panic(expected = "too many pixels")]
fn a_drawing_with_a_pixel_too_many() {
    parse(file("########\n").as_bytes());
}

#[test]
#[should_panic(expected = "neither # nor .")]
fn a_heading_that_names_nothing() {
    parse(file("#\n= \n").as_bytes());
}

#[test]
#[should_panic(expected = "out of order")]
fn a_glyph_that_is_there_twice() {
    parse(file("#\n= !\n").as_bytes());
}

#[test]
#[should_panic(expected = "a glyph is missing")]
fn a_file_that_ends_early() {
    parse(b"= !\n#\n");
}

#[test]
fn glyph_numbers() {
    assert_eq!(glyph(' '), 0);
    assert_eq!(glyph('!'), 1);
    assert_eq!(glyph('A'), 33);
    assert_eq!(glyph('~'), 94);
    for c in [
        '\0',
        '\x1b',
        '\x1f',
        '\x7f',
        '\u{80}',
        'é',
        '→',
        '\u{1f600}',
    ] {
        assert_eq!(glyph(c), UNKNOWN, "{c:?}");
    }
}

/// Two glyphs as they are drawn, put into the cell by hand: a column free on
/// the left, 2 rows above.
#[test]
fn drawings_in_the_cell() {
    #[rustfmt::skip]
    let capital_l = [
        0, 0,
        0b0100_0000, 0b0100_0000, 0b0100_0000, 0b0100_0000, 0b0100_0000,
        0b0100_0000, 0b0100_0000, 0b0100_0000, 0b0100_0000, 0b0111_1110,
        0, 0, 0, 0,
    ];
    assert_eq!(*rows(glyph('L')), capital_l);
    #[rustfmt::skip]
    let small_y = [
        0, 0, 0, 0, 0,
        0b0100_0010, 0b0100_0010, 0b0100_0010, 0b0100_0010, 0b0100_0010,
        0b0100_0110, 0b0011_1010, 0b0000_0010, 0b0000_0010, 0b0011_1100,
        0,
    ];
    assert_eq!(*rows(glyph('y')), small_y);
    // The widest: all 7 columns, and the row above the free one.
    assert_eq!(rows(glyph('T'))[2], 0b0111_1111);
    assert_eq!(rows(glyph('_'))[13], 0b0111_1111);
}

#[test]
fn a_number_without_a_glyph_shows_the_mark() {
    assert_eq!(rows(96), rows(UNKNOWN));
    assert_eq!(rows(255), rows(UNKNOWN));
}

#[test]
fn every_glyph_is_different_and_keeps_its_edges_free() {
    assert_eq!(*rows(font::BLANK), [0; 16]);
    for a in 0..=UNKNOWN {
        for row in rows(a) {
            assert_eq!(row & 0x80, 0, "glyph {a} touches the one before it");
        }
        assert_eq!([rows(a)[0], rows(a)[1], rows(a)[15]], [0; 3], "glyph {a}");
        for b in 0..a {
            // One pixel is not enough to tell two characters apart.
            let differing: u32 = rows(a)
                .iter()
                .zip(rows(b))
                .map(|(x, y)| (x ^ y).count_ones())
                .sum();
            assert!(differing >= 3, "glyphs {a} and {b}: {differing} pixels");
        }
    }
}
