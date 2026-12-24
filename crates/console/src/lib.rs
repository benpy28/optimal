//! Text on a framebuffer, for the Optimal kernel's console (Phase 1d).
//!
//! - [`font`]: the glyphs, drawn for Optimal (`font.txt`), read at compile
//!   time.
//! - [`screen`]: what the bootloader says about the framebuffer, checked, and
//!   colours in its pixel format.
//! - [`paint`]: how many rows and columns of text fit, and drawing them.
//! - [`log`]: the boot log, text that scrolls.
//! - [`report`]: a crash report, a page that never scrolls and needs no
//!   memory, so it works when little else does.
//! - [`early`]: what was printed before there was memory for a log.
//!
//! The framebuffer is only ever written ([`Frame`]): reading one back is
//! very slow on real hardware. Everything here takes text as text. Nothing in
//! it is a command: escape sequences, from a device's name say, show as marks.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod early;
pub mod font;
pub mod log;
pub mod paint;
pub mod report;
pub mod screen;

#[cfg(test)]
mod suite;

/// Framebuffer memory, as bytes that can only be written.
pub trait Frame {
    /// Write `bytes` from byte `offset` on. All of it is below
    /// [`screen::Screen::len`] and made of whole pixels.
    fn write(&mut self, offset: usize, bytes: &[u8]);
}
