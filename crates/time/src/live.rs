//! The running clock's [`Timeline`], and the two changes made to it while it
//! is being read: a better frequency (the 10 s refinement) and the fallback
//! to another counter (the clocksource watchdog). Both come from the timer's
//! interrupt handler, so they can fall between any two steps of a reader.

use optimal_sync::{Interrupts, Level, Seq, Words};

use crate::freq::{Freq, Scale};
use crate::timeline::Timeline;

/// What the clock runs on at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    /// It keeps time with the fallback, for good.
    pub fallback: bool,
    pub timeline: Timeline,
    pub freq: Freq,
}

const FALLBACK: usize = 0;
const BASE_TICKS: usize = 1;
const BASE_NS: usize = 2;
const MULT: usize = 3;
const SHIFT: usize = 4;
const NUM: usize = 5;
const DEN: usize = 6;

/// A reader copies what it needs and starts again if a change overlapped, so
/// reads wait for no lock.
pub struct Live<I>(Seq<7, I>);

fn pack(n: Now) -> [u64; 7] {
    [
        u64::from(n.fallback),
        n.timeline.base_ticks,
        n.timeline.base_ns,
        n.timeline.scale.mult,
        u64::from(n.timeline.scale.shift),
        n.freq.num(),
        n.freq.den(),
    ]
}

fn timeline(w: &Words<7>) -> Timeline {
    Timeline {
        base_ticks: w.get(BASE_TICKS),
        base_ns: w.get(BASE_NS),
        scale: Scale {
            mult: w.get(MULT),
            shift: w.get(SHIFT) as u32,
        },
    }
}

impl<I: Interrupts> Live<I> {
    /// `level` is that of the lock for changing it.
    pub fn new(level: Level, timeline: Timeline, freq: Freq) -> Live<I> {
        Live(Seq::new(
            level,
            pack(Now {
                fallback: false,
                timeline,
                freq,
            }),
        ))
    }

    pub fn now(&self) -> Now {
        let (fallback, timeline, num, den) = self
            .0
            .read(|w| (w.get(FALLBACK) != 0, timeline(w), w.get(NUM), w.get(DEN)));
        Now {
            fallback,
            timeline,
            freq: Freq::new(num, den).expect("only valid frequencies are stored"),
        }
    }

    pub fn fallback(&self) -> bool {
        self.0.read(|w| w.get(FALLBACK) != 0)
    }

    /// The time at a reading that `counter` takes of the counter in use (the
    /// fallback, if its argument is true); `None` if it gives none.
    ///
    /// The reading is taken as part of the read: one taken after a change is
    /// never converted with the Timeline from before it, which could give
    /// more nanoseconds than the new one does a moment later.
    #[inline]
    pub fn ns(&self, counter: impl Fn(bool) -> Option<u64>) -> Option<u64> {
        self.0.read(|w| {
            let fallback = w.get(FALLBACK) != 0;
            let t = timeline(w);
            counter(fallback).map(|raw| t.ns(raw))
        })
    }

    /// Take a new frequency from now on, by what `counter` reads: continuous
    /// and monotonic ([`Timeline::rebase`]). Refused (false) on the fallback.
    pub fn rebase(&self, freq: Freq, counter: impl FnOnce() -> u64) -> bool {
        let mut w = self.0.writer();
        if w.words().get(FALLBACK) != 0 {
            return false;
        }
        let old = timeline(w.words());
        // Read inside the change: whoever read the counter later than this
        // reads again, so no reading past the rebase point is converted with
        // the old Timeline.
        w.change(|| {
            Some(pack(Now {
                fallback: false,
                timeline: old.rebase(counter(), freq),
                freq,
            }))
        })
    }

    /// Keep time with the fallback from now on, for good. `start` gets the
    /// Timeline so far and makes the new one, at or past the time it reads
    /// the old counter at, or gives `None` to change nothing. Returns where
    /// the new one starts; `None` too if this was done before.
    pub fn switch(&self, start: impl FnOnce(Timeline) -> Option<(Timeline, Freq)>) -> Option<u64> {
        let mut w = self.0.writer();
        if w.words().get(FALLBACK) != 0 {
            return None;
        }
        let old = timeline(w.words());
        let mut base = None;
        w.change(|| {
            // As in rebase.
            let (timeline, freq) = start(old)?;
            base = Some(timeline.base_ns);
            Some(pack(Now {
                fallback: true,
                timeline,
                freq,
            }))
        });
        base
    }
}
