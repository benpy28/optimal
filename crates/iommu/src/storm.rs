//! Fault storms (design/drivers.md, "Fault storms"): who causes so many
//! faults that the unit should stop recording theirs, and when a unit gets
//! so many that the kernel should look at it on a clock, not when it calls.
//!
//! A second here starts with the first fault counted in it, so twice the
//! limit less one can pass around the end of one.

use alloc::collections::BTreeMap;

const SECOND: u64 = 1_000_000_000;
/// Faults of one requester ID in a second; one more is a storm.
pub const PER_SOURCE: u32 = 100;
/// The same for a whole unit.
pub const PER_UNIT: u32 = 1000;
/// IDs counted at a time. One device can make up requester IDs, on a bus
/// with no port that checks them; then the unit's limit is what holds.
const SOURCES: usize = 1024;

/// Faults since `start`.
#[derive(Clone, Copy, Debug)]
struct Window {
    start: u64,
    faults: u32,
}

impl Window {
    fn over(&self, now: u64) -> bool {
        now.saturating_sub(self.start) >= SECOND
    }
}

/// A requester ID whose faults the unit no longer records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quiet {
    pub source: u16,
    /// When, and how many faults it had caused in all until then, as far as
    /// they were counted.
    pub since: u64,
    pub faults: u64,
}

/// One unit's faults.
#[derive(Debug, Default)]
pub struct Meter {
    /// By ID: the current second, and all.
    sources: BTreeMap<u16, (Window, u64)>,
    /// No window in `sources` starts before this.
    oldest: u64,
    unit: Option<Window>,
    flooded: bool,
    quiet: BTreeMap<u16, Quiet>,
}

impl Meter {
    /// Count a fault of `source`. True once, when it goes past
    /// [`PER_SOURCE`]: then the unit has to stop recording its faults.
    pub fn fault(&mut self, now: u64, source: u16) -> bool {
        self.lost(now);
        if self.quiet.contains_key(&source) {
            return false;
        }
        let new = Window {
            start: now,
            faults: 0,
        };
        if self.sources.len() == SOURCES && !self.sources.contains_key(&source) {
            // Those whose second is over make room. If the oldest one's is
            // not, there is nothing to look for.
            if now.saturating_sub(self.oldest) >= SECOND {
                self.sources.retain(|_, s| !s.0.over(now));
                let starts = self.sources.values().map(|s| s.0.start);
                self.oldest = starts.min().unwrap_or(now);
            }
            if self.sources.len() == SOURCES {
                return false;
            }
        }
        let (window, all) = self.sources.entry(source).or_insert((new, 0));
        if window.over(now) {
            *window = new;
        }
        window.faults += 1;
        *all += 1;
        if window.faults <= PER_SOURCE {
            return false;
        }
        let quiet = Quiet {
            source,
            since: now,
            faults: *all,
        };
        self.quiet.insert(source, quiet);
        self.sources.remove(&source);
        true
    }

    /// Count a fault whose source is not known: one the unit had no room to
    /// record stands for all it lost since the last look.
    pub fn lost(&mut self, now: u64) {
        self.tick(now);
        let window = self.unit.get_or_insert(Window {
            start: now,
            faults: 0,
        });
        window.faults = window.faults.saturating_add(1);
        self.flooded |= window.faults > PER_UNIT;
    }

    /// Is the unit past [`PER_UNIT`]? It is until a whole second has passed
    /// under it.
    pub fn flooded(&mut self, now: u64) -> bool {
        self.tick(now);
        self.flooded
    }

    fn tick(&mut self, now: u64) {
        let Some(window) = self.unit.filter(|w| w.over(now)) else {
            return;
        };
        let calm = window.faults <= PER_UNIT;
        self.flooded &= !calm;
        // Still flooded: the next second starts now, to be watched whole.
        self.unit = self.flooded.then_some(Window {
            start: now,
            faults: 0,
        });
    }

    /// The IDs whose faults are no longer recorded, in order.
    pub fn quiet(&self) -> impl Iterator<Item = &Quiet> {
        self.quiet.values()
    }
}
