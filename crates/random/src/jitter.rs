//! Timing jitter: how long the same small piece of work takes, over and over.
//! It varies with whatever else the CPU's caches, its clocks and its memory
//! are doing, which nobody outside the machine sees to the cycle.

use core::hint::black_box;

/// Bytes the work walks over.
pub const SCRATCH: usize = 1024;

/// Steps of the work in one sample.
const STEPS: u32 = 64;

/// Something to time.
pub struct Work {
    scratch: [u8; SCRATCH],
    place: usize,
    last: u64,
}

impl Work {
    pub fn new(now: u64) -> Work {
        Work {
            scratch: [0; SCRATCH],
            place: 0,
            last: now,
        }
    }

    /// Does the work once and returns how long it took, from the end of the
    /// time before, by `clock`. Every step depends on the one before it, and
    /// the walk goes on where the last one stopped.
    pub fn sample(&mut self, mut clock: impl FnMut() -> u64) -> u64 {
        for _ in 0..STEPS {
            if let Some(byte) = self.scratch.get_mut(self.place) {
                *byte = black_box(byte.wrapping_mul(5).wrapping_add(self.last as u8 | 1));
                self.place = (self.place * 9 + usize::from(*byte) + 61) % SCRATCH;
            }
        }
        let now = clock();
        let took = now.wrapping_sub(self.last);
        self.last = now;
        took
    }
}

/// The part of a sample that is judged and credited: its low byte.
pub fn raw(sample: u64) -> u8 {
    sample as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_is_the_time_since_the_last() {
        let mut times = [110u64, 125, 125, 3].into_iter();
        let mut w = Work::new(100);
        assert_eq!(w.sample(|| times.next().unwrap()), 10);
        assert_eq!(w.sample(|| times.next().unwrap()), 15);
        assert_eq!(w.sample(|| times.next().unwrap()), 0);
        // A counter set back is odd, not a crash.
        assert_eq!(w.sample(|| times.next().unwrap()), 3u64.wrapping_sub(125));
    }

    #[test]
    fn the_work_is_done_and_differs() {
        let mut w = Work::new(1);
        w.sample(|| 7);
        let (scratch, place) = (w.scratch, w.place);
        assert!(scratch.iter().filter(|b| **b != 0).count() > 32);
        w.sample(|| 7);
        assert!(w.scratch != scratch && w.place != place);
    }

    /// The same walk worked out in Python.
    #[test]
    fn the_walk_is_the_one_intended() {
        let mut w = Work::new(1);
        for now in [7, 300, 1000] {
            w.sample(|| now);
        }
        let sum =
            (w.scratch.iter()).fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(*b)));
        assert_eq!((w.place, sum), (139, 230230451710757824));
    }

    #[test]
    fn the_low_byte_is_judged() {
        assert_eq!(raw(0x1234), 0x34);
    }
}
