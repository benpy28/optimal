//! A crash report on the screen.
//!
//! It starts at the top, over the log, whose last lines stay visible below
//! it. It never scrolls: what went wrong is in its first lines. What does not
//! fit is left out, and the last row says so.

use crate::Frame;
use crate::font;
use crate::log::TAB;
use crate::paint::Painter;

/// What the last row says when there is more.
pub const MORE: &str = "... the rest is on the serial port only";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// The next character's row is not cleared yet.
    NewRow,
    InRow,
    Full,
}

pub struct Report {
    painter: Painter,
    column: usize,
    row: usize,
    state: State,
}

impl Report {
    pub const fn new(painter: Painter) -> Report {
        Report {
            painter,
            column: 0,
            row: 0,
            state: State::NewRow,
        }
    }

    /// Draw `text` where the last one ended.
    pub fn write(&mut self, frame: &mut impl Frame, text: &str) {
        for c in text.chars() {
            match c {
                '\n' => self.new_line(frame),
                '\r' => self.column = 0,
                '\t' => {
                    self.column = ((self.column / TAB + 1) * TAB).min(self.painter.columns());
                }
                _ => self.put(frame, font::glyph(c)),
            }
        }
    }

    fn put(&mut self, frame: &mut impl Frame, glyph: u8) {
        if self.column >= self.painter.columns() {
            self.new_line(frame);
        }
        if self.start_row(frame) {
            self.painter.draw(frame, self.column, self.row, &[glyph]);
            self.column += 1;
        }
    }

    fn new_line(&mut self, frame: &mut impl Frame) {
        if self.start_row(frame) {
            self.row += 1;
            self.column = 0;
            self.state = State::NewRow;
        }
    }

    /// Clear the row the next character goes to, if it is a new one. False if
    /// there is none left.
    fn start_row(&mut self, frame: &mut impl Frame) -> bool {
        match self.state {
            State::InRow => return true,
            State::Full => return false,
            State::NewRow => {}
        }
        if self.row < self.painter.rows() {
            self.clear_row(frame, self.row);
            self.state = State::InRow;
            return true;
        }
        self.state = State::Full;
        let last = self.painter.rows() - 1;
        self.clear_row(frame, last);
        for (column, c) in MORE.chars().enumerate() {
            self.painter.draw(frame, column, last, &[font::glyph(c)]);
        }
        false
    }

    fn clear_row(&self, frame: &mut impl Frame, row: usize) {
        const RUN: [u8; 32] = [font::BLANK; 32];
        for column in (0..self.painter.columns()).step_by(RUN.len()) {
            self.painter.draw(frame, column, row, &RUN);
        }
    }
}
