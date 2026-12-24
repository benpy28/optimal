//! The TSC frequency from windows timed by another clock, on a machine
//! that may stop the CPU at any moment (a virtual CPU on a busy host).
//!
//! Reading the TSC once when a window opens and once when it is seen to
//! close makes every delay in seeing it look like a faster TSC. Here each
//! end is bracketed by two reads instead, so a window gives two bounds that
//! hold whatever was delayed: it lasted at least from the read after it
//! opened to the last read before it was still open, and at most from the
//! read before it opened to the first read after it had closed. Bounds from
//! several windows are combined, and more are taken until they are close.

/// The TSC at the four points of one window.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    /// Before and after the write that opened it.
    pub open: (u64, u64),
    /// Before the last poll that found it open, after the first that found
    /// it closed.
    pub close: (u64, u64),
}

/// TSC ticks per window: at least `lo`, at most `hi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub lo: u64,
    pub hi: u64,
}

impl Bounds {
    pub const UNKNOWN: Bounds = Bounds {
        lo: 0,
        hi: u64::MAX,
    };

    pub fn with(self, w: Window) -> Bounds {
        Bounds {
            lo: self.lo.max(w.close.0.saturating_sub(w.open.1)),
            hi: self.hi.min(w.close.1.saturating_sub(w.open.0)),
        }
    }

    /// Whether the bounds are within 0.2% of each other. Two clocks that
    /// drift against each other can make them cross by a little; crossing by
    /// more than that means one of the clocks is wrong, so it is not close.
    pub fn close(self) -> bool {
        self.lo != 0 && self.hi.abs_diff(self.lo) <= self.lo / 500
    }

    /// The middle, as ticks per second, for windows of `count` ticks of a
    /// clock running at `clock_hz`.
    pub fn hz(self, count: u64, clock_hz: u64) -> u64 {
        let mid = (self.lo as u128 + self.hi as u128) / 2;
        (mid * clock_hz as u128 / count as u128).min(u64::MAX as u128) as u64
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::testrng::Rng;

    #[test]
    fn hand_worked() {
        // A window of 1000 ticks opened at 105 (between 100 and 110), so it
        // closed at 1105. The last poll that found it open began at 1100;
        // the next one found it closed and was over at 1112.
        let b = Bounds::UNKNOWN.with(Window {
            open: (100, 110),
            close: (1100, 1112),
        });
        assert_eq!(b, Bounds { lo: 990, hi: 1012 });
        assert!(!b.close()); // 22 apart, 0.2% of 990 is 1
        // Stopped for 500 ticks at the close: only the upper bound suffers.
        let late = Window {
            open: (0, 0),
            close: (999, 1501),
        };
        assert_eq!(Bounds::UNKNOWN.with(late), Bounds { lo: 999, hi: 1501 });
        // Together they are as good as the better of each.
        let both = b.with(late);
        assert_eq!(both, Bounds { lo: 999, hi: 1012 });
        let both = both.with(Window {
            open: (0, 0),
            close: (500, 1000),
        });
        assert_eq!(both, Bounds { lo: 999, hi: 1000 });
        assert!(both.close());
        // 1000 ticks (999.5 rounded down) in 10 ticks of a 100 Hz clock.
        assert_eq!(both.hz(10, 100), 9990);
        assert!(!Bounds::UNKNOWN.close());
        // Crossed by 0.1% is drift; crossed by 1% is a broken clock.
        assert!(Bounds { lo: 1000, hi: 999 }.close());
        assert!(!Bounds { lo: 1000, hi: 990 }.close());
    }

    /// A virtual CPU that shares its core: it runs for 1 to 4 ms, then is
    /// stopped for up to `max_off`. Time is in TSC ticks at 2.7 GHz.
    struct Cpu {
        now: u64,
        stop_at: u64,
        max_off: u64,
    }
    const HZ: u64 = 2_700_000_000;
    const MS: u64 = HZ / 1000;
    const PIT: u64 = 1_193_182;
    const COUNT: u64 = 59_659;

    impl Cpu {
        fn spend(&mut self, rng: &mut Rng, ticks: u64) {
            self.now += ticks;
            if self.now >= self.stop_at {
                self.now += rng.below(self.max_off + 1);
                self.stop_at = self.now + MS + rng.below(3 * MS);
            }
        }
        /// A port access: when the device saw it, with time before and after.
        fn port(&mut self, rng: &mut Rng) -> u64 {
            self.spend(rng, 4000);
            let at = self.now;
            self.spend(rng, 4000);
            at
        }
        fn window(&mut self, rng: &mut Rng) -> Window {
            let a = self.now;
            let end = self.port(rng) + COUNT * HZ / PIT;
            let b = self.now;
            let mut last = b;
            loop {
                let before = self.now;
                if self.port(rng) >= end {
                    return Window {
                        open: (a, b),
                        close: (last, self.now),
                    };
                }
                last = before;
            }
        }
    }

    #[test]
    fn a_busy_host_does_not_move_the_result() {
        let truth = COUNT * HZ / PIT;
        let (mut old_wrong, mut most) = (0, 0);
        for seed in 0..300 {
            let rng = &mut Rng::new(seed);
            let mut cpu = Cpu {
                now: 0,
                stop_at: rng.below(3 * MS),
                max_off: 12 * MS,
            };
            let (mut b, mut n) = (Bounds::UNKNOWN, 0);
            while !b.close() {
                b = b.with(cpu.window(rng));
                n += 1;
                assert!(b.lo <= truth && truth <= b.hi, "seed {seed}: {b:?}");
                assert!(n < 100, "seed {seed}: still {b:?}");
            }
            most = n.max(most);
            let hz = b.hz(COUNT, PIT);
            assert!(hz.abs_diff(HZ) * 500 <= HZ, "seed {seed}: {hz}");
            // What was done before: the shortest of five windows, each from
            // one read at the open to one read at the close.
            let old = (0..5)
                .map(|_| {
                    let w = cpu.window(rng);
                    (w.close.1 - w.open.0) * PIT / COUNT
                })
                .min()
                .unwrap();
            assert!(old >= HZ - HZ / 10_000);
            old_wrong += (old.abs_diff(HZ) * 50 > old) as u32;
        }
        // The model is only worth something if it shows the old failure.
        assert!(old_wrong > 0);
        std::println!("old method wrong {old_wrong} of 300; new took at most {most} windows");
    }
}
