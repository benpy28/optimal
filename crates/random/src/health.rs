//! The two health tests of NIST SP 800-90B, section 4.4, for a source of
//! bytes credited with 1/8 bit each. Both are set so that a source as good as
//! that fails once in 2^20 samples (tests per window, for the second).

/// Repetition count test: this many equal samples in a row fail. One more
/// than 20 / (1/8).
pub const REPEATS: u32 = 161;

/// Adaptive proportion test: of a window of 512 samples, this many equal to
/// the first fail. One more than the smallest k for which a binomial of 512
/// draws at 2^(-1/8) is at most k with a probability of 1 - 2^-20.
pub const WINDOW: u32 = 512;
pub const IN_WINDOW: u32 = 497;

#[derive(Clone, Debug)]
pub struct Health {
    last: Option<u8>,
    repeats: u32,
    first: u8,
    seen: u32,
    equal: u32,
}

impl Default for Health {
    fn default() -> Health {
        Health::new()
    }
}

impl Health {
    pub const fn new() -> Health {
        Health {
            last: None,
            repeats: 0,
            first: 0,
            seen: 0,
            equal: 0,
        }
    }

    /// Whether the source still looks healthy with this sample.
    pub fn check(&mut self, sample: u8) -> bool {
        if self.last == Some(sample) {
            self.repeats += 1;
        } else {
            self.last = Some(sample);
            self.repeats = 1;
        }
        if self.seen == 0 {
            self.first = sample;
            self.equal = 0;
        }
        if sample == self.first {
            self.equal += 1;
        }
        self.seen += 1;
        if self.seen == WINDOW {
            self.seen = 0;
        }
        self.repeats < REPEATS && self.equal < IN_WINDOW
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_fail_at_the_limit() {
        let mut h = Health::new();
        for i in 1..REPEATS {
            assert!(h.check(5), "{i}");
        }
        assert!(!h.check(5));
        // A different one just before starts the count again.
        let mut h = Health::new();
        for _ in 1..REPEATS {
            assert!(h.check(5));
        }
        assert!(h.check(6));
        for _ in 1..REPEATS {
            assert!(h.check(5));
        }
        assert!(!h.check(5));
    }

    /// `other` of the window's samples differ from its first, spread out so
    /// that no run is long.
    fn window(h: &mut Health, other: u32) -> bool {
        let every = WINDOW / other;
        (0..WINDOW).fold(true, |ok, i| {
            let differs = i % every == every - 1 && i / every < other;
            h.check(if differs { 9 } else { 3 }) && ok
        })
    }

    #[test]
    fn a_window_fails_at_the_limit() {
        assert!(!window(&mut Health::new(), WINDOW - IN_WINDOW));
        assert!(window(&mut Health::new(), WINDOW - IN_WINDOW + 1));
    }

    #[test]
    fn windows_are_counted_apart() {
        let mut h = Health::new();
        for _ in 0..4 {
            assert!(window(&mut h, WINDOW - IN_WINDOW + 1));
        }
        assert!(!window(&mut h, WINDOW - IN_WINDOW));
    }
}
