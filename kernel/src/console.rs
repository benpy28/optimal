//! Where the kernel's text goes: the serial port always, and the screen as
//! soon as there is one (optimal_console draws it).
//!
//! - Until the kernel has its own page tables and heap, text is only kept
//!   ([`Early`]); [`init`] then puts it on the screen first.
//! - The boot log scrolls. It is drawn a row at a time, and the lock is let
//!   go in between, so interrupts never wait for more than a row.
//! - A crash report ([`crash`]) is a page of its own. It shares nothing with
//!   the log that could be locked or broken by whatever crashed, needs no
//!   memory, and works from the moment the bootloader's answers are read.
//!
//! The serial port goes first, so nothing about the screen can keep a line
//! from it.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use optimal_console::Frame;
use optimal_console::early::Early;
use optimal_console::log::Log;
use optimal_console::paint::{Colours, Painter};
use optimal_console::report::Report;
use optimal_console::screen::{Rgb, Screen};

use crate::arch::{cpu, percpu};
use crate::bootinfo::BootInfo;
use crate::mm::frames;
use crate::serial::Serial;
use crate::sync::{IrqSpinLock, Once, order};

#[cfg(feature = "ktest")]
mod tests;

pub const LOG_COLOURS: Colours = Colours {
    text: Rgb(0xd6, 0xde, 0xeb),
    background: Rgb(0x0b, 0x16, 0x26),
};
pub const CRASH_COLOURS: Colours = Colours {
    text: Rgb(0xff, 0xff, 0xff),
    background: Rgb(0x7a, 0x10, 0x20),
};

/// Room for what is printed before [`init`]: about 10 lines, less than 1 KiB.
const EARLY_BYTES: usize = 4096;

#[expect(
    clippy::large_enum_variant,
    reason = "there is one, a static, and the big variant is for before there is a heap"
)]
enum State {
    /// No screen yet, or never one.
    Early(Early<EARLY_BYTES>),
    On(Log),
    /// There is no screen to draw on.
    Off,
}

static STATE: IrqSpinLock<State> = IrqSpinLock::new(order::CONSOLE, State::Early(Early::new()));

/// How much text [`init`] found kept.
#[cfg(feature = "ktest")]
static EARLY_USED: AtomicU64 = AtomicU64::new(0);

/// The framebuffer, once the bootloader's answers are read.
static SCREEN: Once<Screen> = Once::new();
/// Where it is mapped now: in Limine's direct map, then in the kernel's.
static ADDRESS: AtomicU64 = AtomicU64::new(0);

/// Set by [`crash`], never cleared: from then on text goes to the report.
static CRASHED: AtomicBool = AtomicBool::new(false);
/// Somebody is drawing on the report. Whoever finds it set crashed while
/// drawing, and leaves the screen alone: the owner never goes on.
static REPORTING: AtomicBool = AtomicBool::new(false);
/// How far the report has got; only used by who set `REPORTING`.
static REPORT: Exclusive = Exclusive(core::cell::UnsafeCell::new(None));

struct Exclusive(core::cell::UnsafeCell<Option<Report>>);
// SAFETY: only reached by who changed REPORTING from false to true, until it
// is false again.
unsafe impl Sync for Exclusive {}

/// The mapped framebuffer.
struct Mapped {
    address: u64,
    len: usize,
}

impl Mapped {
    fn new(screen: &Screen) -> Mapped {
        Mapped {
            address: ADDRESS.load(Ordering::Relaxed),
            len: screen.len(),
        }
    }
}

impl Frame for Mapped {
    fn write(&mut self, offset: usize, bytes: &[u8]) {
        assert!(offset <= self.len && bytes.len() <= self.len - offset);
        let to = self.address + offset as u64;
        let (words, rest) = bytes.as_chunks::<8>();
        if to.is_multiple_of(8) {
            for (at, word) in (to..).step_by(8).zip(words) {
                // SAFETY: the bytes are inside the framebuffer (checked
                // above), all of which is mapped writable at `address`;
                // nothing in Rust refers to it. The address is aligned.
                unsafe { (at as *mut u64).write_volatile(u64::from_ne_bytes(*word)) };
            }
        } else {
            for (at, byte) in (to..).zip(words.as_flattened()) {
                // SAFETY: as above.
                unsafe { (at as *mut u8).write_volatile(*byte) };
            }
        }
        for (at, byte) in (to + words.as_flattened().len() as u64..).zip(rest) {
            // SAFETY: as above.
            unsafe { (at as *mut u8).write_volatile(*byte) };
        }
    }
}

/// Take the framebuffer the bootloader found, so that crash reports can use
/// it. Call once, with Limine's direct map still in use.
pub fn found(info: &BootInfo) {
    if let Some(fb) = &info.framebuffer
        && let Ok(screen) = fb.screen
    {
        ADDRESS.store(info.hhdm + fb.phys, Ordering::Relaxed);
        SCREEN.set(screen);
    }
}

/// The direct map moved, and the framebuffer with it.
pub fn moved(info: &BootInfo) {
    if let Some(fb) = &info.framebuffer {
        ADDRESS.store(frames::phys_to_virt(fb.phys), Ordering::Relaxed);
    }
}

/// Turn the boot log on the screen on. Call once, when the heap is up.
pub fn init(info: &BootInfo) {
    let Some(screen) = SCREEN.get() else {
        *STATE.lock() = State::Off;
        match &info.framebuffer {
            Some(fb) => crate::println!(
                "screen: warning: can't draw on {}x{} @ {} bpp, pitch {}: {:?}",
                fb.width,
                fb.height,
                fb.bpp,
                fb.pitch,
                fb.screen.err()
            ),
            None => crate::println!("screen: none (headless)"),
        }
        return;
    };
    let painter = Painter::new(*screen, LOG_COLOURS);
    let mut log = match Log::new(painter) {
        Ok(log) => log,
        Err(_) => {
            *STATE.lock() = State::Off;
            crate::println!("screen: warning: no memory for the boot log's text");
            return;
        }
    };
    painter.clear(&mut Mapped::new(screen));
    {
        let mut state = STATE.lock();
        if let State::Early(early) = &*state {
            #[cfg(feature = "ktest")]
            EARLY_USED.store(
                (early.text().len() + early.lost()) as u64,
                Ordering::Relaxed,
            );
            log.push(early.text());
            if early.lost() > 0 {
                let _ = writeln!(
                    Pushed(&mut log),
                    "\n[{} bytes are on the serial port only]",
                    early.lost()
                );
            }
        }
        *state = State::On(log);
    }
    crate::println!(
        "screen: {}x{} @ {} bpp; {} columns, {} rows, glyphs x{}",
        screen.width(),
        screen.height(),
        info.framebuffer.map_or(0, |fb| fb.bpp),
        painter.columns(),
        painter.rows(),
        painter.scale()
    );
}

struct Pushed<'a>(&'a mut Log);

impl Write for Pushed<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.push(s);
        Ok(())
    }
}

/// From here on, everything printed is a crash report. Safe to call anywhere,
/// also from a handler that interrupted the console, and more than once: a
/// crash while reporting one goes on in the same report.
pub fn crash() {
    CRASHED.store(true, Ordering::Relaxed);
}

/// The CPU that is printing, or [`NOBODY`].
static PRINTING: AtomicU32 = AtomicU32::new(NOBODY);
const NOBODY: u32 = u32::MAX;
/// How many times a CPU has finished printing.
static PRINTED: AtomicU32 = AtomicU32::new(0);
/// How long, in time-stamp counter ticks, a CPU waits for any other to finish
/// its line: 1 s at 4 GHz. A line of 100 characters takes 10 ms, but the host
/// of a virtual CPU may stop it in the middle of one.
const LINE_PATIENCE: u64 = 4_000_000_000;

/// What `print!` does. Lines of different CPUs don't get mixed up, except when
/// one takes far too long: this is no lock, so that printing can't deadlock,
/// also not in a handler that interrupted printing, nor with any lock held.
pub fn print(args: fmt::Arguments) {
    let me = percpu::this().index;
    let begin = || PRINTING.compare_exchange(NOBODY, me, Ordering::Acquire, Ordering::Relaxed);
    let mut turn = begin();
    let mut from = cpu::rdtsc();
    let mut printed = PRINTED.load(Ordering::Relaxed);
    while turn.is_err_and(|who| who != me)
        && !CRASHED.load(Ordering::Relaxed)
        && cpu::rdtsc().wrapping_sub(from) < LINE_PATIENCE
    {
        crate::cpus::patience();
        let now = PRINTED.load(Ordering::Relaxed);
        if now != printed {
            (printed, from) = (now, cpu::rdtsc());
        }
        turn = begin();
    }
    let _ = Console.write_fmt(args);
    if turn.is_ok() {
        PRINTED.fetch_add(1, Ordering::Relaxed);
        PRINTING.store(NOBODY, Ordering::Release);
    }
}

/// What `print!` writes to.
struct Console;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let _ = Serial.write_str(s);
        if CRASHED.load(Ordering::Relaxed) {
            report(s);
        } else {
            log(s);
        }
        Ok(())
    }
}

fn log(s: &str) {
    match &mut *STATE.lock() {
        State::Early(early) => return early.push(s),
        State::On(log) => log.push(s),
        State::Off => return,
    }
    // A row for each time the lock is taken. A handler that prints in between
    // may draw some of ours, or all; then there is nothing left to do.
    while draw_row() {}
}

fn draw_row() -> bool {
    let mut state = STATE.lock();
    let (State::On(log), Some(screen)) = (&mut *state, SCREEN.get()) else {
        return false;
    };
    log.step(&mut Mapped::new(screen))
}

fn report(s: &str) {
    let Some(screen) = SCREEN.get() else {
        return;
    };
    if REPORTING.swap(true, Ordering::Acquire) {
        return;
    }
    // SAFETY: REPORTING was false and is ours now, so nothing else uses it.
    let report = unsafe { &mut *REPORT.0.get() };
    report
        .get_or_insert_with(|| Report::new(Painter::new(*screen, CRASH_COLOURS)))
        .write(&mut Mapped::new(screen), s);
    REPORTING.store(false, Ordering::Release);
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => { $crate::print!("{}\n", format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::console::print(format_args!($($arg)*)) };
}
