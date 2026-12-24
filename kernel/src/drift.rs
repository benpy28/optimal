//! The clock-drift exchange (Phase 1c; design/scheduler.md, "Time and
//! idle"): with `drift=<seconds>` on the command line, the kernel writes its
//! clock on the serial port once a second, and scripts/drift-test.py on
//! the other end notes when each line arrives by the host's own clock. The
//! slope of one against the other is the kernel clock's error, measured
//! against something it was never calibrated against.
//!
//! What counts is when a line's first byte arrives, so that byte is sent
//! right after the clock is read, with the transmitter empty and
//! interrupts off; the reading follows it.

use core::sync::atomic::{Ordering, compiler_fence};

use crate::arch::cpu;
use crate::{clock, serial, time};

const SECOND: u64 = 1_000_000_000;

/// Longest run: a day.
const MAX_SECONDS: u32 = 86_400;

/// Write `seconds` + 1 lines, a second apart, then say so. Starts once the
/// clock's frequency is refined, which is when it stays the same for good.
pub fn run(word: &str) {
    let seconds = match word.parse::<u32>() {
        Ok(n) if (1..=MAX_SECONDS).contains(&n) => n,
        _ => {
            crate::println!("drift: not a number of seconds from 1 to {MAX_SECONDS}: {word}");
            return;
        }
    };
    if crate::irq::controllers().is_some() {
        while !time::refine::finished() {
            core::hint::spin_loop();
        }
        time::refine::report();
    }
    let Some(kind) = clock::kind() else {
        crate::println!("drift: no clock");
        return;
    };
    let name = time::watchdog::name(kind);
    crate::println!("drift: {seconds} s, clock {name}");
    let start = clock::now_ns() + SECOND;
    for n in 0..=u64::from(seconds) {
        while clock::now_ns() < start + n * SECOND {
            core::hint::spin_loop();
        }
        serial::drain();
        let were_on = cpu::interrupts_disable();
        let now = clock::now_ns();
        compiler_fence(Ordering::SeqCst);
        serial::write_byte(b'T');
        if were_on {
            cpu::interrupts_enable();
        }
        crate::println!(" {n} {now}");
        // Says in the log if it falls back, so a run on two clocks is not
        // taken for one.
        time::watchdog::report();
    }
    crate::println!("drift: done");
}
