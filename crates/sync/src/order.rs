//! The order locks are taken in, so that CPUs never wait for each other in a
//! circle (design/core.md, "Lock ordering deadlocks").
//!
//! Each lock has a level. While a CPU holds locks, it takes only locks of a
//! level above all of theirs, so two of the same level are never held together
//! either. A circle would need someone to go back down.

use core::sync::atomic::{AtomicU64, Ordering};

/// Where a lock comes in the order: 0 is taken first, 63 last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Level(u8);

impl Level {
    pub const fn new(level: u8) -> Level {
        assert!(level < 64);
        Level(level)
    }

    pub fn number(self) -> usize {
        self.0.into()
    }

    fn bit(self) -> u64 {
        1 << self.0
    }
}

/// A lock was about to be taken with one held that belongs after it, or
/// beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfOrder {
    pub wanted: Level,
    /// The highest held.
    pub held: Level,
}

/// The levels of the locks one CPU holds. Only that CPU changes it, with
/// interrupts off; it is an atomic so that others may look.
#[derive(Debug, Default)]
pub struct Held(AtomicU64);

impl Held {
    pub const fn new() -> Held {
        Held(AtomicU64::new(0))
    }

    /// The CPU is about to wait for a lock of this level.
    pub fn taking(&self, wanted: Level) -> Result<(), OutOfOrder> {
        let held = self.0.load(Ordering::Relaxed);
        if let Some(highest) = held.checked_ilog2()
            && highest >= u32::from(wanted.0)
        {
            return Err(OutOfOrder {
                wanted,
                held: Level(highest as u8),
            });
        }
        self.0.store(held | wanted.bit(), Ordering::Relaxed);
        Ok(())
    }

    /// It has let go of it. In any order: that can't make anyone wait. (But
    /// the lock taken first puts interrupts back, so it has to go last:
    /// check [`Held::none`] there.)
    pub fn released(&self, level: Level) {
        let held = self.0.load(Ordering::Relaxed);
        self.0.store(held & !level.bit(), Ordering::Relaxed);
    }

    pub fn none(&self) -> bool {
        self.0.load(Ordering::Relaxed) == 0
    }
}
