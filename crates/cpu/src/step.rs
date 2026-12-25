//! Whether two CPUs' time-stamp counters are in step, so that a time read on
//! one and then on the other never goes back.
//!
//! The two pass a turn back and forth. Each reads its counter once it has the
//! turn, and hands the reading on with it. A reading therefore really
//! comes after the one it was handed, and with counters in step it is no
//! smaller. If the other CPU's counter is `d` ahead of the boot CPU's, then
//! - it reads at least `d` more than what it was handed: `d <= forth`, the
//!   smallest such difference,
//! - and the boot CPU reads at least `-d` more: `-d <= back`.
//!
//! So `d` is within `-back ..= forth`, a range as wide as the fastest round
//! trip. The counters are in step when neither is negative: then no order of
//! events anyone could see is wrong by them.

use crate::atomic::{AtomicU64, Ordering};
use crate::const_unless_loom;

/// Rounds at most, and at least: a busy host may take milliseconds for each,
/// so after [`BUDGET_NS`] the fewest do.
pub const ROUNDS: u64 = 256;
pub const ROUNDS_MIN: u64 = 16;
pub const BUDGET_NS: u64 = 5_000_000;
/// A range wider than this says little: every round was interrupted, as on a
/// busy host. Such a meeting goes on until [`LOOSE_BUDGET_NS`] is spent.
pub const LOOSE_NS: u64 = 10_000;
pub const LOOSE_BUDGET_NS: u64 = 50_000_000;

/// Whether to stop after `rounds` rounds and `spent_ns`, with counters known
/// to within `off_by_ns`.
pub fn enough(rounds: u64, spent_ns: u64, off_by_ns: u64) -> bool {
    let (most, budget) = if off_by_ns > LOOSE_NS {
        (u64::MAX, LOOSE_BUDGET_NS)
    } else {
        (ROUNDS, BUDGET_NS)
    };
    rounds >= ROUNDS_MIN && (rounds >= most || spent_ns >= budget)
}
/// How often the other CPU's counter is set right before it is given up.
pub const ATTEMPTS: usize = 4;

/// The turn: even is the boot CPU's, odd the other's. This one ends it.
const LAST: u64 = u64::MAX;

/// What one meeting of the two found, in ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// The other CPU's counter is at most this far ahead of the boot CPU's.
    pub forth: i64,
    /// And at most this far behind.
    pub back: i64,
}

impl Bounds {
    pub fn in_step(self) -> bool {
        self.forth >= 0 && self.back >= 0
    }

    /// The most the counters can differ by, either way.
    pub fn off_by(self) -> u64 {
        self.forth.unsigned_abs().max(self.back.unsigned_abs())
    }

    /// What to add to the other CPU's counter to bring the middle of the
    /// range to the boot CPU's.
    pub fn correction(self) -> i64 {
        // Halved first: the difference of two i64s may not fit one.
        (self.back / 2).wrapping_sub(self.forth / 2)
    }
}

/// Where the two meet. Used once.
#[derive(Debug)]
pub struct Meeting {
    turn: AtomicU64,
    reading: AtomicU64,
    result: AtomicU64,
}

/// How much later `now` is than `then`. The counters wrap (one behind zero
/// reads as one near 2^64).
fn since(now: u64, then: u64) -> i64 {
    now.wrapping_sub(then) as i64
}

impl Meeting {
    const_unless_loom! {
        #[expect(clippy::new_without_default, reason = "used in constants")]
        pub const fn new() -> Meeting {
            Meeting {
                turn: AtomicU64::new(0),
                reading: AtomicU64::new(0),
                result: AtomicU64::new(0),
            }
        }
    }

    /// The boot CPU's side. `read` reads its counter, no earlier than
    /// anything before it. `enough` says whether to stop, given the rounds
    /// done and what they found ([`enough`]).
    /// `wait` is called while the other CPU has the turn, and gives up by
    /// returning false.
    pub fn boot(
        &self,
        mut read: impl FnMut() -> u64,
        mut enough: impl FnMut(u64, Bounds) -> bool,
        mut wait: impl FnMut() -> bool,
    ) -> Option<Bounds> {
        let (mut forth, mut back) = (i64::MAX, i64::MAX);
        let mut round = 0;
        loop {
            let mine = read();
            self.reading.store(mine, Ordering::Relaxed);
            self.turn.store(2 * round + 1, Ordering::Release);
            self.wait_for(2 * round + 2, &mut wait)?;
            let theirs = self.reading.load(Ordering::Relaxed);
            forth = forth.min(since(theirs, mine));
            back = back.min(since(read(), theirs));
            round += 1;
            if enough(round, Bounds { forth, back }) {
                break;
            }
        }
        self.reading.store(back as u64, Ordering::Relaxed);
        self.turn.store(LAST, Ordering::Release);
        // Any even turn that wasn't used: the other CPU's last word.
        self.wait_for(0, &mut wait)?;
        let forth = self.result.load(Ordering::Relaxed) as i64;
        Some(Bounds { forth, back })
    }

    /// The other CPU's side.
    pub fn other(
        &self,
        mut read: impl FnMut() -> u64,
        mut wait: impl FnMut() -> bool,
    ) -> Option<Bounds> {
        let mut forth = i64::MAX;
        let mut round = 0;
        loop {
            let turn = self.wait_past(2 * round, &mut wait)?;
            let handed = self.reading.load(Ordering::Relaxed);
            if turn == LAST {
                self.result.store(forth as u64, Ordering::Relaxed);
                self.turn.store(0, Ordering::Release);
                return Some(Bounds {
                    forth,
                    back: handed as i64,
                });
            }
            let mine = read();
            forth = forth.min(since(mine, handed));
            self.reading.store(mine, Ordering::Relaxed);
            self.turn.store(turn + 1, Ordering::Release);
            round += 1;
        }
    }

    fn wait_for(&self, turn: u64, wait: &mut impl FnMut() -> bool) -> Option<()> {
        while self.turn.load(Ordering::Acquire) != turn {
            if !wait() {
                return None;
            }
        }
        Some(())
    }

    /// Waits until the turn is no longer `turn`, and returns what it is.
    fn wait_past(&self, turn: u64, wait: &mut impl FnMut() -> bool) -> Option<u64> {
        loop {
            let now = self.turn.load(Ordering::Acquire);
            if now != turn {
                return Some(now);
            }
            if !wait() {
                return None;
            }
        }
    }
}
