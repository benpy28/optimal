//! Rows and columns of text on the screen, and drawing them.

use crate::Frame;
use crate::font;
use crate::screen::{Pixel, Rgb, Screen};

/// Glyphs get twice, three times... as big as soon as that many columns and
/// rows still fit. 45 rows hold the longest usual crash report. So text is
/// as drawn up to 1080 rows, double at 1440 and triple on a 4K screen.
pub const GOOD_COLUMNS: usize = 100;
pub const GOOD_ROWS: usize = 45;
const MAX_SCALE: usize = 8;

/// The colours of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colours {
    pub text: Rgb,
    pub background: Rgb,
}

/// Draws text on a screen, in cells counted from 0 at the top left. What the
/// cells leave over is split between the edges.
#[derive(Clone, Copy, Debug)]
pub struct Painter {
    screen: Screen,
    scale: usize,
    columns: usize,
    rows: usize,
    left: usize,
    top: usize,
    text: Pixel,
    background: Pixel,
}

impl Painter {
    pub fn new(screen: Screen, colours: Colours) -> Painter {
        let scale = (screen.width() / (font::WIDTH * GOOD_COLUMNS))
            .min(screen.height() / (font::HEIGHT * GOOD_ROWS))
            .clamp(1, MAX_SCALE);
        let (w, h) = (font::WIDTH * scale, font::HEIGHT * scale);
        let (columns, rows) = (screen.width() / w, screen.height() / h);
        Painter {
            screen,
            scale,
            columns,
            rows,
            left: (screen.width() - columns * w) / 2,
            top: (screen.height() - rows * h) / 2,
            text: screen.pixel(colours.text),
            background: screen.pixel(colours.background),
        }
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// How many pixels wide and high one of the font's is.
    pub fn scale(&self) -> usize {
        self.scale
    }

    /// Fill the whole screen with the background, edges included.
    pub fn clear(&self, frame: &mut impl Frame) {
        // With the size of a pixel known when it is compiled, writing one is
        // a move or two and not a call to memcpy.
        match self.screen.pixel_bytes() {
            2 => self.clear_pixels::<2>(frame),
            3 => self.clear_pixels::<3>(frame),
            _ => self.clear_pixels::<4>(frame),
        }
    }

    fn clear_pixels<const BYTES: usize>(&self, frame: &mut impl Frame) {
        let run = [first(&self.background); 16];
        let run: &[[u8; BYTES]] = &run;
        for y in 0..self.screen.height() {
            for x in (0..self.screen.width()).step_by(run.len()) {
                let n = run.len().min(self.screen.width() - x);
                frame.write(self.screen.offset(x, y), run[..n].as_flattened());
            }
        }
    }

    /// Draw `glyphs` side by side from `column` of `row` on. Those that would
    /// be past the last column or row are left out.
    ///
    /// Goes along each row of pixels in turn, not glyph by glyph: memory that
    /// is mapped write-combining takes neighbouring bytes many at a time.
    pub fn draw(&self, frame: &mut impl Frame, column: usize, row: usize, glyphs: &[u8]) {
        if row >= self.rows {
            return;
        }
        let glyphs = &glyphs[..glyphs.len().min(self.columns.saturating_sub(column))];
        match self.screen.pixel_bytes() {
            2 => self.draw_pixels::<2>(frame, column, row, glyphs),
            3 => self.draw_pixels::<3>(frame, column, row, glyphs),
            _ => self.draw_pixels::<4>(frame, column, row, glyphs),
        }
    }

    fn draw_pixels<const BYTES: usize>(
        &self,
        frame: &mut impl Frame,
        column: usize,
        row: usize,
        glyphs: &[u8],
    ) {
        let text: [u8; BYTES] = first(&self.text);
        let background: [u8; BYTES] = first(&self.background);
        let cell = font::WIDTH * self.scale;
        let mut line = [background; font::WIDTH * MAX_SCALE];
        let line = &mut line[..cell];
        for font_y in 0..font::HEIGHT {
            for repeat in 0..self.scale {
                let y = self.top + (row * font::HEIGHT + font_y) * self.scale + repeat;
                for (i, &glyph) in glyphs.iter().enumerate() {
                    let bits = font::rows(glyph)[font_y];
                    for (x, pixels) in line.chunks_exact_mut(self.scale).enumerate() {
                        let on = bits & (0x80 >> x) != 0;
                        for pixel in pixels {
                            *pixel = if on { text } else { background };
                        }
                    }
                    let x = self.left + (column + i) * cell;
                    frame.write(self.screen.offset(x, y), line.as_flattened());
                }
            }
        }
    }
}

/// The bytes of a pixel that its format uses.
fn first<const BYTES: usize>(pixel: &Pixel) -> [u8; BYTES] {
    core::array::from_fn(|i| pixel[i])
}
