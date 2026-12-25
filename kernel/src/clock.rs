//! The kernel clock: nanoseconds since the clock started, from the counter
//! crate::time chose (optimal_time::select::clock).
//!
//! - The TSC and a 64-bit HPET are read and converted with no lock,
//!   through an optimal_time::timeline::Timeline.
//! - A narrow counter (the 24- or 32-bit PM timer, a 32-bit HPET) is
//!   extended to 64 bits as it is read (optimal_time::counter::Extend),
//!   under a lock, so every read on every CPU sees one ordered count.
//!   Extending needs a read at least once per wrap (4.7 s for a 24-bit
//!   PM timer), so crate::timer arms a housekeeping event every
//!   [`housekeeping_ns`] while the clock is narrow.
//!
//! The TSC's frequency can change once after start-up: the 10 s
//! refinement (crate::time::refine) calls [`rebase`]. And the TSC can be
//! dropped for good: when the clocksource watchdog (crate::time::watchdog)
//! finds it unstable, [`switch`] moves the clock to its fallback, the
//! reference it was watched against (the HPET, else the PM timer),
//! continuing from where the TSC's timeline was. The Timeline, frequency
//! and which counter is in use therefore change together, in an
//! optimal_time::live::Live: a reader copies them and retries if a change
//! overlapped, so reads stay lock-free.
//!
//! Monotonic: the Timeline is (optimal_time::timeline), the extended
//! count is as long as it is read once per wrap, the TSC is read with
//! `rdtsc_ordered` so a read never moves before an earlier instruction,
//! and a switch starts the new timeline at or past the old one. (A TSC
//! that goes backwards breaks this until the watchdog's next check, at
//! most a second; reads in between can go back with it. Guarding every
//! read against that would put an atomic read-modify-write on the
//! clock's fastest path, shared by every CPU once there are several, so
//! the guarantee is instead that the new timeline starts past them.)
//! Across CPUs too: the TSC is the clock only if every CPU's is in step
//! (crate::cpus::setup), so that a read that comes after another CPU's read
//! never gives less. The other counters are one for the whole machine.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use optimal_time::counter::Extend;
use optimal_time::freq::Freq;
use optimal_time::live::Live;
use optimal_time::select::{Clock, Reference};
use optimal_time::timeline::Timeline;

use crate::arch::cpu;
use crate::sync::{self, IrqSpinLock, Once, order};
use crate::time::{Counter, Time};

/// A counter the clock can keep time with.
struct Source {
    kind: Clock,
    counter: Counter<'static>,
    freq: Freq,
    /// Some for a narrow counter: its extension.
    narrow: Option<IrqSpinLock<Extend>>,
    bits: u32,
}

impl Source {
    fn new(kind: Clock, counter: Counter<'static>, freq: Freq) -> Source {
        let bits = counter.bits();
        Source {
            kind,
            counter,
            freq,
            narrow: (bits < 64).then(|| IrqSpinLock::new(order::CLOCK_BITS, Extend::new(bits, 0))),
            bits,
        }
    }
}

struct State {
    /// The source at start-up, then the one [`switch`] falls back to.
    sources: [Option<Source>; 2],
    live: Live<sync::Cpu>,
}

impl State {
    fn source(&self, fallback: bool) -> &Source {
        self.sources[usize::from(fallback)]
            .as_ref()
            .expect("only an existing source is in use")
    }

    fn current(&self) -> &Source {
        self.source(self.live.fallback())
    }
}

static STATE: Once<State> = Once::new();

/// The TSC as the clock reads it: in test builds with a faked fault
/// (crate::time::fake), as the fault makes it read.
fn tsc() -> u64 {
    let t = cpu::rdtsc_ordered();
    #[cfg(feature = "ktest")]
    let t = crate::time::fake::tsc(t);
    t
}

/// Start the clock at 0 from now. Once, after crate::time::init. `None`
/// when there is no clock (crate::time warned already).
pub fn init(t: &'static Time) -> Option<Clock> {
    let kind = t.clock?;
    let first = match kind {
        Clock::Tsc | Clock::TscNotInvariant => {
            let f = t.tsc_estimate()?.freq;
            Source::new(kind, Counter::TscAt(f), f)
        }
        Clock::Hpet => {
            let h = t.hpet.as_ref()?;
            Source::new(kind, Counter::Hpet(h), h.caps.freq())
        }
        Clock::PmTimer => Source::new(kind, Counter::Pm(t.pm.as_ref()?), optimal_time::pm::FREQ),
    };
    // The TSC falls back to the reference it is watched against
    // (crate::time::watchdog): the HPET or the PM timer, never the PIT.
    let fallback = match (kind, t.reference) {
        (Clock::Tsc, Some(Reference::Hpet)) => t
            .hpet
            .as_ref()
            .map(|h| Source::new(Clock::Hpet, Counter::Hpet(h), h.caps.freq())),
        (Clock::Tsc, Some(Reference::PmTimer)) => {
            t.pm.as_ref()
                .map(|p| Source::new(Clock::PmTimer, Counter::Pm(p), optimal_time::pm::FREQ))
        }
        _ => None,
    };
    let raw = match first.counter {
        Counter::TscAt(_) => tsc(),
        c => c.raw()?,
    };
    let freq = first.freq;
    let timeline = match &first.narrow {
        None => Timeline::new(freq, raw),
        Some(ext) => {
            *ext.lock() = Extend::new(first.bits, raw);
            Timeline::new(freq, 0)
        }
    };
    STATE.set(State {
        sources: [Some(first), fallback],
        live: Live::new(order::CLOCK, timeline, freq),
    });
    Some(kind)
}

/// Nanoseconds since [`init`]; 0 before it, or with no clock.
pub fn now_ns() -> u64 {
    let Some(s) = STATE.get() else {
        return 0;
    };
    let wide = s.live.ns(|fallback| {
        let src = s.source(fallback);
        src.narrow.is_none().then(|| raw(src))
    });
    if let Some(ns) = wide {
        return ns;
    }
    // A narrow source is only ever in use for good (at start-up, or after
    // the one switch), so its Timeline no longer changes.
    let src = s.current();
    let ext = src.narrow.as_ref().expect("a narrow source");
    let mut e = ext.lock();
    // A PM timer read that two neighbours never confirm (100 tries)
    // leaves the count where it was: time stands still for that read
    // rather than jumping.
    let total = match src.counter.raw() {
        Some(r) => e.update(r),
        None => e.total(),
    };
    s.live.now().timeline.ns(total)
}

fn raw(s: &Source) -> u64 {
    match s.counter {
        // The common case, without the match in Counter::raw.
        Counter::TscAt(_) => tsc(),
        c => c.raw().unwrap_or(0),
    }
}

/// While the clock is a narrow counter: the longest gap allowed between
/// reads, a quarter of its wrap period, so interrupts held off for a
/// while still leave plenty of margin. `None` for a 64-bit counter.
pub fn housekeeping_ns() -> Option<u64> {
    let s = STATE.get()?;
    let src = s.current();
    src.narrow.as_ref()?;
    Some(src.freq.ticks_to_ns(1u64 << src.bits) / 4)
}

/// The clock's frequency now: the TSC's after the refinement, if it
/// changed it, or the fallback's after a switch.
pub fn freq() -> Option<Freq> {
    STATE.get().map(|s| s.live.now().freq)
}

/// Take a new frequency for the TSC from now on (crate::time::refine).
/// Continuous and monotonic (optimal_time::timeline::Timeline::rebase).
/// Refused (false) unless the clock is the TSC.
pub fn rebase(freq: Freq) -> bool {
    let Some(s) = STATE.get() else { return false };
    // Only the first source can be the TSC, and Live refuses the fallback.
    if !matches!(s.source(false).kind, Clock::Tsc | Clock::TscNotInvariant) {
        return false;
    }
    s.live.rebase(freq, || {
        // The TSC is not read before the odd count can be seen.
        cpu::mfence();
        tsc()
    })
}

/// What the clock would fall back to ([`switch`]), while it has not.
pub fn fallback() -> Option<Clock> {
    let s = STATE.get()?;
    if s.live.fallback() {
        return None;
    }
    s.sources[1].as_ref().map(|f| f.kind)
}

/// Drop the TSC for good and keep time with the fallback from now on
/// (crate::time::watchdog, with the timer's lock held). The new timeline
/// starts at the old one's time now, or at `floor_ns` if that is later
/// (after the TSC went backwards), so the clock never goes backwards.
/// Returns where the new timeline starts, or `None`, changing nothing,
/// with no fallback, after a switch, or when the fallback gives no
/// reading.
pub fn switch(floor_ns: u64) -> Option<u64> {
    let s = STATE.get()?;
    let fb = s.sources[1].as_ref()?;
    s.live.switch(|old| {
        // As in rebase.
        cpu::mfence();
        let at = tsc();
        let r = fb.counter.raw()?;
        let base_ticks = match &fb.narrow {
            None => r,
            Some(ext) => {
                // No reader uses the extension before Live says so.
                *ext.lock() = Extend::new(fb.bits, r);
                0
            }
        };
        let timeline = Timeline {
            base_ticks,
            base_ns: old.ns(at).max(floor_ns),
            scale: fb.freq.scale(),
        };
        Some((timeline, fb.freq))
    })
}

/// Which clock is running.
pub fn kind() -> Option<Clock> {
    STATE.get().map(|s| s.current().kind)
}

/// The clock's counter, with its frequency now, for calibrating other
/// counters against the clock itself.
pub fn counter() -> Option<Counter<'static>> {
    STATE.get().map(|s| {
        // The counter and its frequency from one read: the clock may fall
        // back between two.
        let now = s.live.now();
        match s.source(now.fallback).counter {
            Counter::TscAt(_) => Counter::TscAt(now.freq),
            c => c,
        }
    })
}

/// While the clock is the TSC: a reading of it, as the clock reads it
/// (crate::time::watchdog checks these).
pub fn tsc_raw() -> Option<u64> {
    let s = STATE.get()?;
    matches!(s.current().kind, Clock::Tsc).then(tsc)
}

/// While the clock is a 64-bit counter: its time at the reading `raw`.
pub fn ns_at(raw: u64) -> Option<u64> {
    let s = STATE.get()?;
    let now = s.live.now();
    s.source(now.fallback)
        .narrow
        .is_none()
        .then(|| now.timeline.ns(raw))
}

#[cfg(feature = "ktest")]
mod tests;
