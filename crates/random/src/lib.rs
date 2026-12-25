//! Random numbers for early boot (design/boot.md, "KASLR"): enough to place
//! the kernel and its regions in memory, before anything else runs.
//!
//! The kernel's generator (design/core.md, Phase 3) is another thing: it
//! reseeds, keeps a state per CPU and is what cryptography uses. This one is
//! seeded once and hides addresses.
//!
//! What is random here is how long a fixed piece of work takes, by the
//! timestamp counter ([`jitter`]). Whatever the CPU's own generator gives goes
//! into the pool too, but isn't counted, because nothing here can check it.

#![no_std]
#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "tests"
    )
)]

pub mod blake2b;
pub mod health;
pub mod jitter;
pub mod slot;

use blake2b::Blake2b;
use health::Health;

/// Entropy the pool must be credited with before it is used, in bits.
pub const WANTED_BITS: u32 = 64;

/// Jitter samples credited with one bit in all. design/boot.md has the
/// measurements: every estimate so far is several times this.
pub const SAMPLES_PER_BIT: u32 = 8;

/// Samples taken at most. A counter that stands still never gets there.
pub const MAX_SAMPLES: u32 = 16 * WANTED_BITS * SAMPLES_PER_BIT;

/// Everything gathered, hashed as it comes.
pub struct Pool {
    hash: Blake2b,
    health: Health,
    /// Healthy samples since the last failure.
    good: u32,
    samples: u32,
    failures: u32,
}

/// How the seed came about, for the boot log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credit {
    pub bits: u32,
    pub samples: u32,
    /// Times a health test failed, each of which took all credit away.
    pub failures: u32,
}

impl Credit {
    pub fn enough(&self) -> bool {
        self.bits >= WANTED_BITS
    }
}

impl Default for Pool {
    fn default() -> Pool {
        Pool::new()
    }
}

impl Pool {
    pub const fn new() -> Pool {
        Pool {
            hash: Blake2b::new(),
            health: Health::new(),
            good: 0,
            samples: 0,
            failures: 0,
        }
    }

    /// Mixes in something that isn't credited: it can't hurt, and helps if
    /// it is random after all.
    pub fn add_uncredited(&mut self, value: u64) {
        self.hash.update(&value.to_le_bytes());
    }

    /// Mixes in one jitter sample. False once no more are needed or allowed.
    pub fn add_sample(&mut self, sample: u64) -> bool {
        self.hash.update(&sample.to_le_bytes());
        self.samples += 1;
        if self.health.check(jitter::raw(sample)) {
            self.good += 1;
        } else {
            self.failures += 1;
            self.good = 0;
            self.health = Health::new();
        }
        !self.credit().enough() && self.samples < MAX_SAMPLES
    }

    pub fn credit(&self) -> Credit {
        Credit {
            bits: self.good / SAMPLES_PER_BIT,
            samples: self.samples,
            failures: self.failures,
        }
    }

    pub fn finish(self) -> (Generator, Credit) {
        let credit = self.credit();
        let seed = self.hash.finish();
        let (key, _) = split(seed);
        (Generator { key }, credit)
    }
}

/// Random numbers from one seed. Each step replaces the key, so what was
/// given out before can't be worked out from the state now.
#[derive(Clone)]
pub struct Generator {
    key: [u8; 32],
}

fn split(hash: [u8; 64]) -> ([u8; 32], u64) {
    let mut key = [0; 32];
    for (k, h) in key.iter_mut().zip(hash) {
        *k = h;
    }
    let mut out = [0; 8];
    for (o, h) in out.iter_mut().zip(hash.into_iter().skip(32)) {
        *o = h;
    }
    (key, u64::from_le_bytes(out))
}

impl Generator {
    /// One that gives the same numbers every time: a placeholder until there
    /// is a seed, and for tests.
    pub const fn fixed(key: [u8; 32]) -> Generator {
        Generator { key }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut h = Blake2b::new();
        h.update(&self.key);
        let (key, out) = split(h.finish());
        self.key = key;
        out
    }

    /// A number in 0..n, each equally likely. 0 for n = 0.
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            return 0;
        }
        loop {
            if let Some(x) = remainder(self.next_u64(), n) {
                return x;
            }
        }
    }
}

/// `x % n`, or None for the few numbers at the top that would make the small
/// remainders likelier: those from the largest multiple of n that fits.
fn remainder(x: u64, n: u64) -> Option<u64> {
    let limit = u64::MAX - u64::MAX % n;
    (x < limit).then_some(x % n)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn lively(i: u64) -> u64 {
        i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40
    }

    #[test]
    fn a_healthy_source_is_credited_and_stops() {
        let mut pool = Pool::new();
        let mut n = 0;
        while pool.add_sample(lively(n)) {
            n += 1;
        }
        let credit = pool.credit();
        assert_eq!(
            credit,
            Credit {
                bits: 64,
                samples: 512,
                failures: 0
            }
        );
        assert!(credit.enough());
    }

    #[test]
    fn a_stuck_source_is_never_enough_and_ends() {
        let mut pool = Pool::new();
        while pool.add_sample(40) {}
        let credit = pool.credit();
        assert_eq!(credit.samples, MAX_SAMPLES);
        assert_eq!(credit.failures, MAX_SAMPLES / health::REPEATS);
        assert!(!credit.enough());
    }

    #[test]
    fn a_failure_takes_the_credit_away() {
        let mut pool = Pool::new();
        for i in 0..400 {
            pool.add_sample(lively(i));
        }
        assert_eq!(pool.credit().bits, 50);
        for _ in 0..health::REPEATS {
            pool.add_sample(1);
        }
        assert_eq!(pool.credit().bits, 0);
        assert_eq!(pool.credit().failures, 1);
        // And it can still get there.
        let mut i = 1000;
        while pool.add_sample(lively(i)) {
            i += 1;
        }
        assert!(pool.credit().enough());
        assert_eq!(pool.credit().samples, 400 + health::REPEATS + 512);
    }

    #[test]
    fn everything_given_changes_the_seed() {
        let first = |f: &dyn Fn(&mut Pool)| {
            let mut pool = Pool::new();
            f(&mut pool);
            pool.finish().0.next_u64()
        };
        let outputs = [
            first(&|_| {}),
            first(&|p| p.add_uncredited(1)),
            first(&|p| p.add_uncredited(2)),
            first(&|p| p.add_uncredited(1 << 63)),
            first(&|p| {
                p.add_uncredited(1);
                p.add_uncredited(1);
            }),
            // Bits a sample's health isn't judged by count for the seed.
            first(&|p| {
                p.add_sample(0x1_0003);
            }),
            first(&|p| {
                p.add_sample(0x2_0003);
            }),
        ];
        for (i, a) in outputs.iter().enumerate() {
            assert!(outputs[..i].iter().all(|b| a != b), "{i}");
        }
    }

    /// The first outputs from a key of zeros, by hashlib:
    /// key, out = b2(key)[:32], b2(key)[32:40].
    #[test]
    fn the_generators_first_numbers() {
        let mut g = Generator::fixed([0; 32]);
        let got: Vec<u64> = (0..3).map(|_| g.next_u64()).collect();
        assert_eq!(got, FIRST);
    }

    #[test]
    fn below_is_in_range_and_even() {
        let mut g = Generator::fixed([7; 32]);
        assert_eq!(g.below(0), 0);
        assert_eq!(g.below(1), 0);
        let mut counts = [0u32; 6];
        for _ in 0..60_000 {
            counts[g.below(6) as usize] += 1;
        }
        // Five standard deviations of 10,000 are 456.
        assert!(
            counts.iter().all(|c| c.abs_diff(10_000) < 460),
            "{counts:?}"
        );
    }

    #[test]
    fn remainders_stop_at_a_multiple() {
        let top = u64::MAX - 5; // 2^64 is 6 more than a multiple of 10.
        assert_eq!(remainder(9, 10), Some(9));
        assert_eq!(remainder(10, 10), Some(0));
        assert_eq!(top % 10, 0);
        assert_eq!(remainder(top - 1, 10), Some(9));
        assert_eq!(remainder(top, 10), None);
        assert_eq!(remainder(u64::MAX, 10), None);
    }

    /// With n just over half of the range, a plain remainder would give the
    /// lower half of the results twice as often.
    #[test]
    fn below_has_no_bias() {
        let n = (1 << 63) + (1 << 62);
        let mut g = Generator::fixed([9; 32]);
        let low = (0..10_000).filter(|_| g.below(n) < 1 << 62).count();
        // A third, give or take five standard deviations.
        assert!(low.abs_diff(3_333) < 240, "{low}");
    }

    const FIRST: [u64; 3] = [
        0xfbea_eaa7_4244_53de,
        0x9d46_e9d0_bc90_8833,
        0x4e07_649f_f859_2682,
    ];
}
