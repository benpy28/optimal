//! Modes, colours, and where text goes on the screen.

use std::vec::Vec;

use proptest::prelude::*;

use super::{COLOURS, Memory, mode};
use crate::Frame;
use crate::font;
use crate::paint::Painter;
use crate::screen::{Channel, MAX_PITCH, Mode, Refused, Rgb, Screen};

#[test]
fn sizes_at_their_limits() {
    let refused = |w, h| Screen::new(&mode(w, h, 32)).err();
    assert_eq!(refused(320, 200), None);
    assert_eq!(refused(319, 200), Some(Refused::TooSmall));
    assert_eq!(refused(320, 199), Some(Refused::TooSmall));
    assert_eq!(refused(0, 0), Some(Refused::TooSmall));
    assert_eq!(refused(16_384, 16_384), None);
    assert_eq!(refused(16_385, 200), Some(Refused::TooBig));
    assert_eq!(refused(320, 16_385), Some(Refused::TooBig));
    assert_eq!(refused(u64::MAX / 2, 200), Some(Refused::TooBig));
}

#[test]
fn pitches_at_their_limits() {
    let with = |pitch| {
        Screen::new(&Mode {
            pitch,
            ..mode(640, 480, 24)
        })
        .err()
    };
    assert_eq!(MAX_PITCH, 131_072);
    assert_eq!(with(1920), None);
    assert_eq!(with(1919), Some(Refused::Pitch));
    assert_eq!(with(131_072), None);
    assert_eq!(with(131_073), Some(Refused::TooBig));
    assert_eq!(with(u64::MAX), Some(Refused::TooBig));
}

#[test]
fn depths() {
    for (bits, bytes) in [(15, 2), (16, 2), (24, 3), (32, 4)] {
        assert_eq!(
            Screen::new(&mode(640, 480, bits)).unwrap().pixel_bytes(),
            bytes
        );
    }
    for bits in [0, 1, 4, 8, 14, 17, 30, 31, 33, 64] {
        assert_eq!(
            Screen::new(&mode(640, 480, bits)),
            Err(Refused::Depth),
            "{bits}"
        );
    }
}

#[test]
fn channels_that_make_no_sense() {
    let good = mode(640, 480, 32);
    let c = |size, shift| Channel { size, shift };
    let refused = |m: Mode| Screen::new(&m) == Err(Refused::Channels);
    assert!(refused(Mode {
        red: c(0, 16),
        ..good
    }));
    assert!(refused(Mode {
        red: c(17, 8),
        ..good
    }));
    // Past the top of the pixel, by one bit; and exactly up to it.
    assert!(refused(Mode {
        red: c(8, 25),
        ..good
    }));
    assert!(!refused(Mode {
        red: c(8, 24),
        ..good
    }));
    assert!(refused(Mode {
        red: c(255, 255),
        ..good
    }));
    // Over green by one bit; over blue.
    assert!(refused(Mode {
        red: c(8, 15),
        ..good
    }));
    assert!(refused(Mode {
        green: c(8, 7),
        ..good
    }));
    assert!(refused(Mode {
        blue: c(8, 16),
        ..good
    }));
    // 15 bits a pixel leave the 16th alone.
    assert!(refused(Mode {
        red: c(5, 11),
        ..mode(640, 480, 15)
    }));
    // One 16-bit colour and two small ones fit.
    assert!(!refused(Mode {
        red: c(16, 0),
        green: c(8, 16),
        blue: c(8, 24),
        ..good
    }));
}

#[test]
fn colours_in_each_format() {
    let pixel = |m: Mode, c| u32::from_le_bytes(Screen::new(&m).unwrap().pixel(c));
    let c = Rgb(0xff, 0x80, 0x0b);
    assert_eq!(pixel(mode(640, 480, 32), c), 0x00ff_800b);
    assert_eq!(pixel(mode(640, 480, 24), c), 0x00ff_800b);
    // 31, 32 of 63, 1.
    assert_eq!(pixel(mode(640, 480, 16), c), (31 << 11) | (32 << 5) | 1);
    // 31, 16 of 31, 1.
    assert_eq!(pixel(mode(640, 480, 15), c), (31 << 10) | (16 << 5) | 1);
    // 30-bit colour: full stays full (1023), 80h is 80h 80h's top 10 bits
    // (202h), 0Bh those of 0Bh 0Bh (2Ch).
    let deep = Mode {
        red: Channel {
            size: 10,
            shift: 20,
        },
        green: Channel {
            size: 10,
            shift: 10,
        },
        blue: Channel { size: 10, shift: 0 },
        ..mode(640, 480, 32)
    };
    assert_eq!(pixel(deep, c), 1023 << 20 | 0x202 << 10 | 0x2c);
    // Red and blue the other way round.
    let bgr = Mode {
        red: Channel { size: 8, shift: 0 },
        blue: Channel { size: 8, shift: 16 },
        ..mode(640, 480, 32)
    };
    assert_eq!(pixel(bgr, c), 0x000b_80ff);
}

#[test]
fn len_ends_at_the_last_pixel() {
    // 479 rows of 640 * 3 + 12 bytes, and one without its padding.
    let s = Screen::new(&mode(640, 480, 24)).unwrap();
    assert_eq!(s.len(), 479 * 1932 + 1920);
    assert_eq!(s.offset(5, 2), 2 * 1932 + 15);
    assert!(!s.is_empty());
}

#[test]
fn size_of_text_on_common_screens() {
    for (w, h, scale, columns, rows) in [
        (640, 480, 1, 80, 30),
        (1024, 768, 1, 128, 48),
        (1920, 1080, 1, 240, 67),
        // One short of double in each direction: 1600 by 1440.
        (1599, 1440, 1, 199, 90),
        (1600, 1439, 1, 200, 89),
        (1600, 1440, 2, 100, 45),
        (2560, 1440, 2, 160, 45),
        (2880, 1800, 2, 180, 56),
        (3840, 2160, 3, 160, 45),
        (7680, 4320, 6, 160, 45),
        (16_384, 16_384, 8, 256, 128),
        // On its side, and very wide.
        (1080, 1920, 1, 135, 120),
        (5120, 1440, 2, 320, 45),
    ] {
        let p = Painter::new(Screen::new(&mode(w, h, 32)).unwrap(), COLOURS);
        assert_eq!(
            (p.scale(), p.columns(), p.rows()),
            (scale, columns, rows),
            "{w}x{h}"
        );
    }
}

/// One glyph, pixel by pixel, on a screen with 4 columns and 8 rows left over.
#[test]
fn a_glyph_where_it_belongs() {
    let mut m = Memory::new(&mode(644, 488, 32));
    let p = Painter::new(m.screen, COLOURS);
    assert_eq!((p.columns(), p.rows()), (80, 30));
    p.clear(&mut m);
    m.check_all_drawn();
    p.draw(&mut m, 3, 2, &[font::glyph('L')]);
    // The cell starts at 2 + 3 * 8 = 26, 4 + 2 * 16 = 36; the letter one
    // further right and two lower, 6 wide and 10 high.
    let on = [0xeb, 0xde, 0xd6, 0];
    for y in 0..488 {
        for x in 0..644 {
            let stem = x == 27 && (38..48).contains(&y);
            let foot = y == 47 && (27..33).contains(&x);
            assert_eq!(m.pixel(x, y) == on, stem || foot, "{x}, {y}");
        }
    }
}

#[test]
fn what_does_not_fit_is_not_drawn() {
    let mut m = Memory::new(&mode(640, 480, 32));
    let p = Painter::new(m.screen, COLOURS);
    p.clear(&mut m);
    m.written = 0;
    p.draw(&mut m, 0, 30, &[1]);
    p.draw(&mut m, 80, 0, &[1]);
    p.draw(&mut m, 200, 0, &[1]);
    p.draw(&mut m, 0, 0, &[]);
    assert_eq!(m.written, 0);
    p.draw(&mut m, 79, 29, &[1, 1, 1]);
    assert_eq!(m.written, 8 * 16 * 4);
}

/// What the kernel relies on: every write is inside [`Screen::len`], whatever
/// the screen. Checked without memory, so that big ones take no time.
struct Bounds(usize, usize);

impl Frame for Bounds {
    fn write(&mut self, offset: usize, bytes: &[u8]) {
        assert!(offset + bytes.len() <= self.0);
        self.1 = self.1.max(offset + bytes.len());
    }
}

proptest! {
    #[test]
    fn any_screen_is_refused_or_drawn_on_inside(
        width in prop_oneof![0..20_000u64, any::<u64>()],
        height in prop_oneof![0..20_000u64, any::<u64>()],
        extra in prop_oneof![0..200u64, any::<u64>()],
        bits in prop_oneof![Just(15), Just(16), Just(24), Just(32), any::<u16>()],
        column in 0..3000usize,
        row in 0..1200usize,
    ) {
        let m = Mode {
            width,
            height,
            pitch: width.saturating_mul(u64::from(bits) / 8).saturating_add(extra),
            ..mode(1, 1, bits)
        };
        if let Ok(screen) = Screen::new(&m) {
            prop_assert!(screen.len() as u64 <= m.pitch * m.height);
            let p = Painter::new(screen, COLOURS);
            prop_assert!(p.columns() >= 40 && p.rows() >= 12);
            let mut b = Bounds(screen.len(), 0);
            let glyphs: Vec<u8> = (0..=255).collect();
            p.draw(&mut b, column, row, &glyphs);
            p.draw(&mut b, p.columns() - 1, p.rows() - 1, &glyphs);
        }
    }
}
