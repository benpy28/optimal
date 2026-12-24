//! Tests, over a framebuffer in memory that checks every write.

use std::string::String;
use std::vec;
use std::vec::Vec;

use crate::font;
use crate::paint::{Colours, Painter};
use crate::screen::{Channel, Mode, Rgb, Screen};
use crate::{Frame, screen};

mod font_file;
mod text;
mod whole_screen;

pub const COLOURS: Colours = Colours {
    text: Rgb(0xd6, 0xde, 0xeb),
    background: Rgb(0x0b, 0x16, 0x26),
};

/// What memory holds before anything is drawn.
const JUNK: u8 = 0xa5;

pub fn mode(width: u64, height: u64, bits: u16) -> Mode {
    let c = |size, shift| Channel { size, shift };
    let (red, green, blue) = match bits {
        15 => (c(5, 10), c(5, 5), c(5, 0)),
        16 => (c(5, 11), c(6, 5), c(5, 0)),
        _ => (c(8, 16), c(8, 8), c(8, 0)),
    };
    Mode {
        width,
        height,
        // Rows are often padded.
        pitch: width
            .saturating_mul(u64::from(bits.div_ceil(8)))
            .saturating_add(12),
        bits_per_pixel: bits,
        red,
        green,
        blue,
    }
}

/// Framebuffer memory that takes whole pixels, inside one row of them.
pub struct Memory {
    pub screen: Screen,
    pitch: usize,
    pub bytes: Vec<u8>,
    /// Bytes written so far.
    pub written: usize,
}

impl Memory {
    pub fn new(mode: &Mode) -> Memory {
        Memory {
            screen: Screen::new(mode).expect("a mode the test means to be good"),
            pitch: mode.pitch as usize,
            bytes: vec![JUNK; (mode.pitch * mode.height) as usize],
            written: 0,
        }
    }

    pub fn pixel(&self, x: usize, y: usize) -> &[u8] {
        let at = y * self.pitch + x * self.screen.pixel_bytes();
        &self.bytes[at..at + self.screen.pixel_bytes()]
    }

    /// The text on the screen in `colours`, a line per row without the spaces
    /// at its end; `?` for a cell that is no glyph in them.
    pub fn read(&self, painter: &Painter, colours: Colours) -> Vec<String> {
        let s = painter.scale();
        let left = (self.screen.width() - painter.columns() * 8 * s) / 2;
        let top = (self.screen.height() - painter.rows() * 16 * s) / 2;
        let on = self.screen.pixel(colours.text);
        let off = self.screen.pixel(colours.background);
        let n = self.screen.pixel_bytes();
        let cell = |column: usize, row: usize| -> Option<char> {
            let mut rows = [0u8; 16];
            for y in 0..16 * s {
                for x in 0..8 * s {
                    let p = self.pixel(left + column * 8 * s + x, top + row * 16 * s + y);
                    let bit = 0x80 >> (x / s);
                    if p == &on[..n] {
                        // Every pixel of a big one has to agree.
                        if (x % s, y % s) != (0, 0) && rows[y / s] & bit == 0 {
                            return None;
                        }
                        rows[y / s] |= bit;
                    } else if p != &off[..n] || rows[y / s] & bit != 0 {
                        return None;
                    }
                }
            }
            (0..=font::UNKNOWN)
                .find(|&g| *font::rows(g) == rows)
                .map(|g| match g {
                    font::UNKNOWN => '\u{fffd}',
                    g => char::from(b' ' + g),
                })
        };
        (0..painter.rows())
            .map(|row| {
                let line: String = (0..painter.columns())
                    .map(|column| cell(column, row).unwrap_or('?'))
                    .collect();
                String::from(line.trim_end_matches(' '))
            })
            .collect()
    }

    /// Nothing outside the pixels was touched, and all of them were.
    pub fn check_all_drawn(&self) {
        let row = self.screen.width() * self.screen.pixel_bytes();
        for y in 0..self.screen.height() {
            let line = &self.bytes[y * self.pitch..(y + 1) * self.pitch];
            assert!(line[row..].iter().all(|&b| b == JUNK), "padding of row {y}");
            for x in 0..self.screen.width() {
                let junk = [JUNK; screen::MAX_PIXEL];
                assert_ne!(self.pixel(x, y), &junk[..self.screen.pixel_bytes()]);
            }
        }
    }
}

impl Frame for Memory {
    fn write(&mut self, offset: usize, bytes: &[u8]) {
        let n = self.screen.pixel_bytes();
        assert!(!bytes.is_empty());
        assert!(offset + bytes.len() <= self.screen.len());
        let x = offset % self.pitch;
        assert!(x.is_multiple_of(n) && bytes.len().is_multiple_of(n));
        assert!(x + bytes.len() <= self.screen.width() * n, "past a row");
        self.bytes[offset..offset + bytes.len()].copy_from_slice(bytes);
        self.written += bytes.len();
    }
}
