//! The boot log on the screen: text that scrolls when it reaches the bottom.
//!
//! [`Log::push`] only changes a copy of the text in memory, and
//! [`Log::step`] draws one row of it at a time. So the caller can let go of
//! its lock between rows, and interrupts never wait for a whole screen; a
//! handler that prints in between finds everything in order. Scrolling draws
//! only what differs from what the screen shows, without reading it, and goes
//! up by a quarter of the screen at a time: every line is on the screen as
//! soon as it is printed, but most cost no more than themselves.

use alloc::collections::TryReserveError;
use alloc::vec::Vec;

use crate::Frame;
use crate::font;
use crate::paint::Painter;

/// Distance between tab stops.
pub(crate) const TAB: usize = 8;

pub struct Log {
    painter: Painter,
    /// The glyph every cell should show, row by row.
    text: Vec<u8>,
    /// The glyph it does show.
    shown: Vec<u8>,
    /// Where the next character goes. A column past the last means the next
    /// row, and a row past the last that the text scrolls first: both only
    /// happen when there is something to put there.
    column: usize,
    row: usize,
    /// Rows from the first to before the second may differ from the screen.
    dirty: (usize, usize),
}

/// A scroll makes room for one row in this many, at the bottom.
const SCROLL_PART: usize = 4;

fn blank(cells: usize) -> Result<Vec<u8>, TryReserveError> {
    let mut v = Vec::new();
    v.try_reserve_exact(cells)?;
    v.resize(cells, font::BLANK);
    Ok(v)
}

impl Log {
    /// An empty log, for a screen the caller has [cleared](Painter::clear)
    /// with the same painter.
    pub fn new(painter: Painter) -> Result<Log, TryReserveError> {
        let cells = painter.columns() * painter.rows();
        Ok(Log {
            painter,
            text: blank(cells)?,
            shown: blank(cells)?,
            column: 0,
            row: 0,
            dirty: (0, 0),
        })
    }

    /// Add `text`. Draws nothing.
    pub fn push(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                '\n' => self.new_line(),
                '\r' => self.column = 0,
                '\t' => {
                    self.column = ((self.column / TAB + 1) * TAB).min(self.painter.columns());
                }
                _ => self.put(font::glyph(c)),
            }
        }
    }

    /// The glyphs that row `row` of the screen shows once every
    /// [`step`](Log::step) is done.
    pub fn row(&self, row: usize) -> &[u8] {
        let columns = self.painter.columns();
        &self.text[row * columns..(row + 1) * columns]
    }

    fn put(&mut self, glyph: u8) {
        if self.column >= self.painter.columns() {
            self.new_line();
        }
        self.make_room();
        let (row, columns) = (self.row, self.painter.columns());
        self.text[row * columns + self.column] = glyph;
        self.column += 1;
        self.dirty = if self.dirty.0 == self.dirty.1 {
            (row, row + 1)
        } else {
            (self.dirty.0.min(row), self.dirty.1.max(row + 1))
        };
    }

    fn new_line(&mut self) {
        self.make_room();
        self.row += 1;
        self.column = 0;
    }

    /// Scroll if the next character's row is past the last.
    fn make_room(&mut self) {
        let (columns, rows) = (self.painter.columns(), self.painter.rows());
        if self.row < rows {
            return;
        }
        let up = rows / SCROLL_PART;
        self.text.copy_within(up * columns.., 0);
        self.text[(rows - up) * columns..].fill(font::BLANK);
        self.row = rows - up;
        self.dirty = (0, rows);
    }

    /// Bring the next row that differs up to date on the screen. False once
    /// none does.
    pub fn step(&mut self, frame: &mut impl Frame) -> bool {
        let columns = self.painter.columns();
        while self.dirty.0 < self.dirty.1 {
            let row = self.dirty.0;
            self.dirty.0 += 1;
            let cells = row * columns..(row + 1) * columns;
            let text = &self.text[cells.clone()];
            let shown = &mut self.shown[cells];
            let differs = |(a, b): (&u8, &u8)| a != b;
            let Some(first) = text.iter().zip(shown.iter()).position(differs) else {
                continue;
            };
            let last = text.iter().zip(shown.iter()).rposition(differs);
            let part = first..last.unwrap_or(first) + 1;
            self.painter.draw(frame, first, row, &text[part.clone()]);
            shown[part.clone()].copy_from_slice(&text[part]);
            return true;
        }
        false
    }
}
