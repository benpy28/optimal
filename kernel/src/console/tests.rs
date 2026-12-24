//! Kernel tests of the screen: what is in the framebuffer is what the log
//! says, read back through the same mapping. (scripts/screen-test.sh checks
//! the picture that comes out, crash reports too.)

use optimal_console::font;

use super::*;
use crate::ktest;

/// Compares instead of writing.
struct Same(Mapped);

impl Frame for Same {
    fn write(&mut self, offset: usize, bytes: &[u8]) {
        assert!(offset + bytes.len() <= self.0.len);
        for (i, want) in bytes.iter().enumerate() {
            let at = (self.0.address + (offset + i) as u64) as *const u8;
            // SAFETY: inside the mapped framebuffer, as in Mapped::write.
            let got = unsafe { at.read_volatile() };
            assert_eq!(got, *want, "byte {} of the framebuffer", offset + i);
        }
    }
}

/// Compare every row with the screen, and say if one starts with `text`.
fn check_screen(screen: &Screen, text: &str) -> bool {
    let painter = Painter::new(*screen, LOG_COLOURS);
    let state = STATE.lock();
    let State::On(log) = &*state else {
        panic!("there is a screen, but no log on it");
    };
    let mut found = false;
    for row in 0..painter.rows() {
        let glyphs = log.row(row);
        painter.draw(&mut Same(Mapped::new(screen)), 0, row, glyphs);
        found |= text
            .chars()
            .zip(glyphs)
            .all(|(c, glyph)| font::glyph(c) == *glyph);
    }
    found
}

ktest!(the_screen_shows_the_log, {
    let Some(screen) = SCREEN.get() else {
        // Headless; the log then goes nowhere but the serial port.
        assert!(matches!(&*STATE.lock(), State::Off));
        return;
    };
    crate::println!("screen test: line one");
    assert!(check_screen(screen, "screen test: line one"));
    // Enough lines to scroll it off, on any screen.
    let rows = Painter::new(*screen, LOG_COLOURS).rows();
    let start = crate::clock::now_ns();
    for n in 0..rows {
        // Not on the serial port, which would take most of the time.
        log(&alloc::format!(
            "screen test: scrolling, line {n} of {rows}\n"
        ));
    }
    let each = (crate::clock::now_ns() - start) / rows as u64;
    crate::println!("screen: a line takes {} us", each / 1000);
    assert!(!check_screen(screen, "screen test: line one"));
    assert!(check_screen(
        screen,
        &alloc::format!("screen test: scrolling, line {} of ", rows - 1)
    ));
});

ktest!(the_early_text_fitted, {
    // Printed before the screen was on, so it is what Early has to hold. If
    // boot prints more one day, this says to make it bigger.
    assert!(EARLY_USED.load(Ordering::Relaxed) <= EARLY_BYTES as u64 / 2);
});
